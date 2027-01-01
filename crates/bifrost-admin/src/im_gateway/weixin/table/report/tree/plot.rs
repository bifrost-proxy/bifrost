//! Geometry in logical pixels. Signed coordinates always include the zero axis.
use super::*;
use std::f32::consts::{FRAC_PI_2, PI, TAU};
type Point = (f32, f32);
const LEFT: f32 = 128.;
const RIGHT: f32 = 668.;
const HEIGHT_PLOT: f32 = 244.;
const GRID: Color = [220, 227, 235];

fn dot(img: &mut RgbImage, (x, y): Point, r: f32, color: Color) {
    let k = SCALE as f32;
    let (x, y, r) = (x * k, y * k, r * k);
    for i in (x - r - 1.) as u32..=(x + r + 1.) as u32 {
        for j in (y - r - 1.) as u32..=(y + r + 1.) as u32 {
            let d = (i as f32 - x).hypot(j as f32 - y);
            if let Some(p) = img.get_pixel_mut_checked(i, j) {
                p.0 = blend(p.0, color, (r + 0.5 - d).clamp(0., 1.))
            }
        }
    }
}
fn stroke(img: &mut RgbImage, a: Point, b: Point, width: f32, c: Color) {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let n = (dx.abs().max(dy.abs()) * SCALE as f32).ceil().max(1.) as u32;
    for i in 0..=n {
        let t = i as f32 / n as f32;
        dot(img, (a.0 + t * dx, a.1 + t * dy), width / 2., c)
    }
}
fn block(img: &mut RgbImage, a: Point, b: Point, c: Color) {
    let (x, y) = (a.0.min(b.0), a.1.min(b.1));
    let (w, h) = ((a.0 - b.0).abs(), (a.1 - b.1).abs());
    if w * h > 0. {
        rounded(
            img,
            [
                x.round() as u32,
                y.round() as u32,
                w.round().max(1.) as u32,
                h.round().max(1.) as u32,
            ],
            3,
            c,
        )
    }
}
fn polar(center: Point, a: f32, r: f32) -> Point {
    (center.0 + a.cos() * r, center.1 + a.sin() * r)
}
fn range(p: &Plot) -> (i32, i32) {
    let (mut lo, mut hi) = (0, 0);
    if p.kind == Kind::Scatter {
        for [_, v] in p.series.iter().flat_map(|s| &s.points) {
            lo = lo.min(*v);
            hi = hi.max(*v)
        }
    } else {
        for i in 0..p.labels.len() {
            let (mut neg, mut pos) = (0, 0);
            for s in &p.series {
                let v = s.values[i].unwrap_or_default();
                if p.variant == Some(Variant::Stacked) {
                    neg += v.min(0);
                    pos += v.max(0)
                } else {
                    neg = neg.min(v);
                    pos = pos.max(v)
                }
            }
            lo = lo.min(neg);
            hi = hi.max(pos);
        }
    }
    (lo, if lo == hi { 1 } else { hi })
}
fn polar_label(i: usize, n: usize) -> f32 {
    TAU * i as f32 / n as f32 - FRAC_PI_2
}
const TICK: u32 = 23;
pub(super) fn width(s: &str, size: u32) -> Option<f32> {
    Some(letters(s, size)?.iter().map(|l| l.advance).sum())
}
fn label(b: &mut Banner, text: &str, center: Point, space: u32) -> Option<()> {
    let mut s = text.to_owned();
    while width(&s, TICK)? > space as f32 {
        s = s.trim_end_matches('…').to_string();
        s.pop()?;
        s.push('…');
    }
    let advance = width(&s, TICK)?;
    b.text.push(Text {
        x: (center.0 - advance / 2.).clamp(22., PREVIEW as f32 - 22. - advance) as u32,
        y: center.1 as u32,
        size: TICK,
        color: SECONDARY,
        line: (letters(&s, TICK)?, advance),
    });
    Some(())
}
// Balance long labels by measured advance, including mixed CJK/Latin text.
fn split_label(s: &str, space: u32) -> Option<(&str, &str)> {
    let max = space as f32;
    let full = width(s, TICK)?;
    if full <= max {
        return Some((s, ""));
    }
    let mut used = 0.;
    let mut split = 0;
    let mut best = f32::MAX;
    for (i, c) in s.char_indices() {
        used += Letter::sized(c, TICK)?.advance;
        if used > max {
            break;
        }
        let score = (used - full * 0.5).abs();
        if score <= best || full > 2. * max {
            best = score;
            split = i + c.len_utf8();
        }
    }
    Some(s.split_at(split))
}
fn step(p: &Plot) -> f32 {
    (RIGHT - LEFT) / p.labels.len() as f32
}
fn center_x(i: usize, step: f32) -> f32 {
    LEFT + step * (i as f32 + 0.5)
}
// Short categories on a crowded axis can alternate between two baselines.
// Only stagger if every label fits and the normal two-line layout would elide text.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Labels {
    Wrapped,
    Staggered,
    Elided,
}

fn categories(p: &Plot) -> Option<Labels> {
    let space = step(p) as u32 - 6;
    let mut complete = true;
    let mut stagger = p.labels.len() >= 8;
    for name in &p.labels {
        let (_, tail) = split_label(name, space)?;
        complete &= width(tail, TICK)? <= space as f32;
        stagger &= width(name, TICK)? <= (space * 2) as f32;
    }
    Some(if complete {
        Labels::Wrapped
    } else if stagger {
        Labels::Staggered
    } else {
        Labels::Elided
    })
}

fn columns_fit(p: &Plot) -> Option<bool> {
    if !matches!(p.kind, Kind::Bar | Kind::Area | Kind::Line) || categories(p)? == Labels::Elided {
        return Some(false);
    }
    let space = step(p) as u32 - 6;
    for s in &p.series {
        let start = center_x(0, step(p)) - width(&value(s.values[0]), 24)? / 2.;
        if width(&s.name, 24)? + 58. + 10. > start {
            return Some(false);
        }
        for v in &s.values {
            if width(&value(*v), 24)? > space as f32 {
                return Some(false);
            }
        }
    }
    Some(true)
}
fn value(v: Option<i32>) -> String {
    v.map_or_else(|| "—".into(), |n| n.to_string())
}
// One geometry decision for both the measured legend and painted arcs.
fn key_width(p: &Plot) -> Option<u32> {
    let mut label = 0;
    let mut number = 0;
    for (i, name) in p.labels.iter().enumerate() {
        label = label.max(width(name, 26)?.ceil() as u32);
        number = number.max(width(&p.series[0].values[i]?.to_string(), 26)?.ceil() as u32);
    }
    Some(34 + label + 26 + number)
}
fn beside(p: &Plot) -> bool {
    matches!(p.kind, Kind::Pie | Kind::Radial)
        && p.variant != Some(Variant::SemiDonut)
        && p.x_label.is_empty()
        && p.y_label.is_empty()
        && p.labels.len() <= 6
        && key_width(p).is_some_and(|w| w <= 264)
}
fn slice_labels(b: &mut Banner, p: &Plot, y: u32) -> Option<u32> {
    let w = key_width(p)?.max(194);
    let side = beside(p);
    let pair = !side && w <= INNER / 2 - 22 && p.labels.len() > 1;
    let (start, top, pitch, cell) = if side {
        (
            392 + (288 - w) / 2,
            y - height(p) + (300 - 46 * p.labels.len() as u32) / 2,
            0,
            w,
        )
    } else if pair {
        (MARGIN + (INNER / 2 - w) / 2, y, INNER / 2, w)
    } else {
        (MARGIN, y, 0, INNER)
    };
    let mut bottom = y;
    for (i, name) in p.labels.iter().enumerate() {
        let x = start + pitch * (i as u32 % 2);
        let t = if pair {
            top + 46 * (i as u32 / 2)
        } else if side {
            top + 46 * i as u32
        } else {
            bottom
        };
        let v = p.series[0].values[i]?.to_string();
        let num = width(&v, 26)?.ceil() as u32;
        b.panels.push(([x, t + 10, 17, 17], COLORS[i]));
        b.paragraph(&v, x + cell - num, t, num, 26, PRIMARY)?;
        bottom = bottom.max(b.paragraph(name, x + 34, t, cell - 34 - num - 20, 26, PRIMARY)? + 8);
    }
    Some(bottom)
}
// The image has no hover. Align exact values with the categories once.
// Keep explicit category/value pairs if a label or number would be truncated.
pub(super) fn legend(b: &mut Banner, p: &Plot, mut y: u32) -> Option<u32> {
    if p.slices() {
        return slice_labels(b, p, y);
    } else if columns_fit(p)? {
        for (i, s) in p.series.iter().enumerate() {
            b.panels.push(([34, y + 10, 16, 16], COLORS[i]));
            b.paragraph(&s.name, 58, y, INNER, 24, SECONDARY)?;
            for (j, v) in s.values.iter().enumerate() {
                let number = value(*v);
                let w = width(&number, 24)?.ceil() as u32;
                let x = center_x(j, step(p)) as u32 - w / 2;
                b.paragraph(&number, x, y, w, 24, PRIMARY)?;
            }
            y += 42;
        }
    } else {
        for (i, line) in p.entries().iter().enumerate() {
            b.panels.push(([MARGIN, y + 9, 16, 16], COLORS[i]));
            y = b.paragraph(line, MARGIN + 32, y, INNER - 32, 24, PRIMARY)? + 6;
        }
    }
    Some(y)
}
fn xs(p: &Plot) -> (i32, i32) {
    let mut lo = 0;
    let mut hi = 0;
    for [x, _] in p.series.iter().flat_map(|s| &s.points) {
        lo = lo.min(*x);
        hi = hi.max(*x)
    }
    (lo, if lo == hi { 1 } else { hi })
}
fn ratio(v: i32, (lo, hi): (i32, i32)) -> f32 {
    (v - lo) as f32 / (hi - lo) as f32
}
// Keep zero legible even for highly asymmetric signed data.
fn ticks(lo: i32, hi: i32, horizontal: bool) -> Vec<i32> {
    let minimum = (hi - lo)
        .unsigned_abs()
        .div_ceil(if horizontal { 4 } else { 5 }) as i32;
    let mut base = 1;
    while base * 10 < minimum {
        base *= 10;
    }
    let step = [base, base * 2, base * 5, base * 10]
        .into_iter()
        .find(|v| *v >= minimum)
        .unwrap();
    // Division toward zero rounds both ends inward since lo <= 0 <= hi.
    (lo / step..=hi / step).map(|i| i * step).collect()
}
const PIE_RADIUS: u32 = 208;
fn full_pie(p: &Plot) -> bool {
    p.kind == Kind::Pie && !matches!(p.variant, Some(Variant::Donut | Variant::SemiDonut))
}
pub(super) fn height(p: &Plot) -> u32 {
    if beside(p) {
        304
    } else if full_pie(p) {
        PIE_RADIUS * 2 + 24
    } else if p.variant == Some(Variant::SemiDonut) {
        274
    } else if p.kind == Kind::SingleStackedBar {
        78
    } else if matches!(p.kind, Kind::Line | Kind::Area | Kind::Bar)
        && p.labels
            .iter()
            .all(|s| width(s, TICK).is_some_and(|w| w <= step(p) - 6.))
    {
        300
    } else if matches!(p.kind, Kind::HorizontalBar | Kind::Scatter) {
        306
    } else {
        326
    }
}
pub(super) fn measure(b: &mut Banner, p: &Plot, y: u32) -> Option<()> {
    if p.slices() {
        return Some(());
    }
    let y = y as f32;
    let (lo, hi) = range(p);
    let n = p.labels.len();
    if p.kind == Kind::Radar {
        for (i, v) in p.labels.iter().enumerate() {
            label(
                b,
                v,
                polar((364., y + 153.), polar_label(i, n), 143.),
                if n > 6 { 60 } else { 120 },
            )?
        }
        return Some(());
    }
    let horizontal = p.kind == Kind::HorizontalBar;
    for v in ticks(lo, hi, horizontal) {
        let r = ratio(v, (lo, hi));
        label(
            b,
            &v.to_string(),
            if horizontal {
                (LEFT + r * (RIGHT - LEFT), y + 288.)
            } else {
                (71., y + (1. - r) * HEIGHT_PLOT + 7.)
            },
            105,
        )?;
    }
    if p.kind == Kind::Scatter {
        let (a, z) = xs(p);
        label(b, &a.to_string(), (LEFT, y + 285.), 108)?;
        label(b, &z.to_string(), (RIGHT, y + 285.), 108)?;
    } else {
        let step = step(p);
        let stagger = !horizontal && categories(p)? == Labels::Staggered;
        for (i, s) in p.labels.iter().enumerate() {
            if horizontal {
                if n > 9 && i % 2 != 0 {
                    continue;
                }
                label(
                    b,
                    s,
                    (79., y + 7. + (i as f32 + 0.5) * HEIGHT_PLOT / n as f32),
                    101,
                )?;
            } else {
                let cx = center_x(i, step);
                let width = step as u32 - 6;
                if stagger {
                    label(
                        b,
                        s,
                        (cx, y + if i % 2 == 0 { 282. } else { 309. }),
                        width * 2,
                    )?;
                    continue;
                }
                let (first, rest) = split_label(s, width)?;
                label(b, first, (cx, y + 282.), width)?;
                if !rest.is_empty() {
                    label(b, rest, (cx, y + 309.), width)?
                }
            }
        }
    }
    Some(())
}
pub(super) fn paint(img: &mut RgbImage, p: &Plot, y: u32) {
    let y = y as f32;
    let (l, h) = range(p);
    let n = p.labels.len();
    let side = beside(p);
    let center = (
        if side { 204. } else { 364. },
        y + if side {
            151.
        } else if full_pie(p) {
            PIE_RADIUS as f32 + 2.
        } else {
            146.
        },
    );
    if p.slices() {
        let values = &p.series[0].values;
        let sum = values.iter().flatten().sum::<i32>() as f32;
        let mut done = 0.;
        for (i, v) in values.iter().enumerate() {
            let f = v.unwrap_or(0) as f32 / sum;
            let c = COLORS[i];
            if p.kind == Kind::SingleStackedBar {
                block(
                    img,
                    (48. + done * 632., y + 4.),
                    (48. + (done + f) * 632., y + 62.),
                    c,
                );
            } else {
                let semi = p.variant == Some(Variant::SemiDonut);
                let radial = p.kind == Kind::Radial;
                let r = if radial {
                    134. - i as f32 * 108. / n as f32
                } else if semi {
                    202.
                } else if full_pie(p) && !side {
                    PIE_RADIUS as f32
                } else {
                    145.
                };
                let origin = if semi { (364., y + 248.) } else { center };
                let inner = if radial {
                    r - 88. / n as f32
                } else if matches!(p.variant, Some(Variant::Donut | Variant::SemiDonut)) {
                    r * 0.6
                } else {
                    0.
                };
                let angle = if semi { PI } else { TAU };
                let start = if semi { PI } else { -FRAC_PI_2 };
                let k = SCALE as f32;
                // Inverse sampling avoids holes along the diagonals of wide sectors.
                for row in ((origin.1 - r) * k) as u32..((origin.1 + r) * k) as u32 {
                    let dy = (row as f32 + 0.5) / k - origin.1;
                    if semi && dy > 0. {
                        continue;
                    }
                    let outer = (r * r - dy * dy).max(0.).sqrt();
                    let cut = (inner * inner - dy * dy).max(0.).sqrt();
                    for (a, b) in [(-outer, -cut), (cut, outer)] {
                        for col in
                            ((origin.0 + a) * k).round() as u32..((origin.0 + b) * k).round() as u32
                        {
                            let dx = (col as f32 + 0.5) / k - origin.0;
                            let frac = (dy.atan2(dx) - start).rem_euclid(TAU) / angle;
                            if radial || (done..done + f).contains(&frac) {
                                img.put_pixel(
                                    col,
                                    row,
                                    Rgb(if radial && frac >= f { GRID } else { c }),
                                )
                            }
                        }
                    }
                }
            }
            done += f;
        }
        return;
    }
    if p.kind == Kind::Radar {
        for ring in 1..=4 {
            for i in 0..n {
                stroke(
                    img,
                    polar(center, polar_label(i, n), ring as f32 * 28.),
                    polar(center, polar_label(i + 1, n), ring as f32 * 28.),
                    1.,
                    GRID,
                )
            }
        }
        for (j, s) in p.series.iter().enumerate() {
            let pts: Vec<_> = s
                .values
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    polar(
                        center,
                        polar_label(i, n),
                        112. * ratio(v.unwrap_or(0), (l, h)),
                    )
                })
                .collect();
            for i in 0..n {
                stroke(img, pts[i], pts[(i + 1) % n], 3., COLORS[j]);
                dot(img, pts[i], 4., COLORS[j])
            }
        }
        return;
    }
    let vertical = |v| y + HEIGHT_PLOT * (1. - ratio(v, (l, h)));
    let horizontal = |v| LEFT + (RIGHT - LEFT) * ratio(v, (l, h));
    let sideways = p.kind == Kind::HorizontalBar;
    for v in ticks(l, h, sideways) {
        if v == 0 {
            continue;
        }
        let length = if sideways { HEIGHT_PLOT } else { RIGHT - LEFT };
        for d in (0..length as u32).step_by(12) {
            let point = |t: f32| {
                if sideways {
                    (horizontal(v), y + t)
                } else {
                    (LEFT + t, vertical(v))
                }
            };
            stroke(
                img,
                point(d as f32),
                point((d as f32 + 5.).min(length)),
                1.,
                GRID,
            );
        }
    }
    let base = vertical(0);
    let axis = [135, 150, 168];
    if sideways {
        stroke(
            img,
            (horizontal(0), y),
            (horizontal(0), y + HEIGHT_PLOT),
            1.5,
            axis,
        )
    } else {
        stroke(img, (LEFT, base), (RIGHT, base), 1.5, axis)
    }
    if p.kind == Kind::Scatter {
        let bounds = xs(p);
        for (i, s) in p.series.iter().enumerate() {
            for [x, v] in &s.points {
                dot(
                    img,
                    (LEFT + (RIGHT - LEFT) * ratio(*x, bounds), vertical(*v)),
                    7.,
                    COLORS[i],
                )
            }
        }
        return;
    }
    let stacks = p.variant == Some(Variant::Stacked);
    let step = (if sideways { HEIGHT_PLOT } else { RIGHT - LEFT }) / n as f32;
    let count = if stacks { 1. } else { p.series.len() as f32 };
    let band = (step * 0.65 / count).min(48.);
    let mut sums = vec![[0i32; 2]; n];
    for (i, s) in p.series.iter().enumerate() {
        let color = COLORS[i];
        let mut previous: Option<Point> = None;
        for (j, v) in s.values.iter().enumerate() {
            let Some(v) = *v else {
                previous = None;
                continue;
            };
            let mid = step * (j as f32 + 0.5);
            if matches!(p.kind, Kind::Bar | Kind::HorizontalBar) {
                let sum = &mut sums[j][usize::from(v < 0)];
                let a = if stacks { *sum } else { 0 };
                *sum += v;
                let offset = mid - count * band * 0.5 + if stacks { 0. } else { band * i as f32 };
                if sideways {
                    block(
                        img,
                        (horizontal(a), y + offset),
                        (horizontal(a + v), y + offset + band),
                        color,
                    )
                } else {
                    block(
                        img,
                        (LEFT + offset, vertical(a)),
                        (LEFT + offset + band, vertical(a + v)),
                        color,
                    )
                }
                continue;
            }
            let curr = (LEFT + mid, vertical(v));
            if let Some(prev) = previous {
                let stepped = p.variant == Some(Variant::Step);
                if p.kind == Kind::Area {
                    let k = SCALE as f32;
                    for x in (prev.0 * k) as u32..(curr.0 * k) as u32 {
                        let frac = if stepped {
                            0.
                        } else {
                            ((x as f32 / k - prev.0) / (curr.0 - prev.0)).max(0.)
                        };
                        let edge = prev.1 + frac * (curr.1 - prev.1);
                        for yy in (edge.min(base) * k) as u32..(edge.max(base) * k) as u32 {
                            let px = img.get_pixel_mut(x, yy);
                            px.0 = blend(
                                px.0,
                                color,
                                0.08 + 0.22 * (yy as f32 / k - base).abs() / HEIGHT_PLOT,
                            )
                        }
                    }
                }
                if stepped {
                    stroke(img, prev, (curr.0, prev.1), 3., color);
                    stroke(img, (curr.0, prev.1), curr, 3., color)
                } else {
                    stroke(img, prev, curr, 3., color)
                }
            }
            dot(img, curr, 3.75, color);
            previous = Some(curr)
        }
    }
}
pub(super) fn landscape(
    img: &mut RgbImage,
    Picture {
        x: left,
        y: top,
        width,
        asset,
    }: Picture,
) {
    let (sky, cx) = match asset {
        Asset::Dawn => ([96, 133, 236], 90.),
        Asset::Lake => ([50, 175, 154], 170.),
        Asset::Sunset => ([229, 163, 82], 250.),
    };
    let scale = width as f32 / 360.;
    let origin = (left as f32, top as f32);
    block(
        img,
        origin,
        (origin.0 + width as f32, origin.1 + 215. * scale),
        sky,
    );
    dot(
        img,
        (origin.0 + cx * scale, origin.1 + 74. * scale),
        36. * scale,
        [255, 241, 195],
    );
    let pts = [
        (0., 155.),
        (85., 89.),
        (172., 171.),
        (236., 116.),
        (360., 194.),
    ];
    for pair in pts.windows(2) {
        let [(x, y), (x1, y1)] = [pair[0], pair[1]];
        let k = SCALE as f32 * scale;
        for i in (x * k) as u32..(x1 * k) as u32 {
            let yy = y + (i as f32 / k - x) * (y1 - y) / (x1 - x);
            for j in (yy * k) as u32..(215. * k) as u32 {
                img.put_pixel(left * SCALE + i, top * SCALE + j, Rgb([24, 53, 83]))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn view_preview_ticks_preserve_zero_and_leave_space_for_signed_labels() {
        assert_eq!(ticks(-16, 24, false), [-10, 0, 10, 20]);
        assert_eq!(ticks(0, 25, false), [0, 5, 10, 15, 20, 25]);
        for (lo, hi) in [(-1, 999999), (-3999996, 1), (-20, 20), (0, 1), (0, 25)] {
            for horizontal in [false, true] {
                let positions = ticks(lo, hi, horizontal);
                assert!(positions.contains(&0));
                for (i, v) in positions.iter().enumerate() {
                    assert!((lo..=hi).contains(v));
                    for other in &positions[..i] {
                        let spacing = (ratio(*v, (lo, hi)) - ratio(*other, (lo, hi))).abs();
                        assert!(spacing >= if horizontal { 0.22 } else { 0.135 });
                    }
                }
            }
        }
    }
    #[test]
    fn view_preview_legend_aligns_values_without_hiding_long_categories() {
        let mut p: Plot = serde_json::from_value(json!({
            "title":"Report", "kind":"bar", "labels":["Morning","Noon","Night"],
            "series":[{"name":"kWh","values":[-16,null,24]}]
        }))
        .unwrap();
        let mut b = Banner::default();
        assert!(columns_fit(&p).unwrap());
        legend(&mut b, &p, 300).unwrap();
        assert_eq!(b.text.len(), 4);
        for (j, t) in b.text[1..].iter().enumerate() {
            assert!((t.x as f32 + t.line.1 / 2. - center_x(j, step(&p))).abs() < 1.6);
        }
        let long = "Plant observation station";
        let (a, z) = split_label(long, 174).unwrap();
        assert!(!z.is_empty() && format!("{a}{z}") == long);
        assert!(width(a, TICK).unwrap() <= 174. && width(z, TICK).unwrap() <= 174.);
        p.labels[0] = "W".repeat(32);
        assert!(!columns_fit(&p).unwrap());
        let mut full = Banner::default();
        legend(&mut full, &p, 300).unwrap();
        assert_eq!(
            full.text.iter().map(|l| l.line.0.len()).sum::<usize>(),
            p.entries()[0].chars().count()
        );
        p.labels = vec!["X".into(); 12];
        assert_eq!(categories(&p), Some(Labels::Wrapped));
        p.labels = vec!["WWM".into(); 12];
        assert_eq!(categories(&p), Some(Labels::Staggered));
        let mut axis = Banner::default();
        p.series[0].values = vec![Some(-999999); 12];
        measure(&mut axis, &p, 20).unwrap();
        let labels = &axis.text[axis.text.len() - 12..];
        assert!(labels
            .iter()
            .enumerate()
            .all(|(i, t)| t.y == 302 + 27 * (i as u32 % 2) && t.line.0.len() == 3));
        assert!(!columns_fit(&p).unwrap());
    }
    #[test]
    fn view_preview_pie_legend_right_aligns_exact_totals() {
        let p: Plot = serde_json::from_value(json!({
            "title":"Report", "kind":"pie", "labels":["A","B","C"],
            "series":[{"name":"min","values":[0,42,999999]}]
        }))
        .unwrap();
        let mut b = Banner::default();
        legend(&mut b, &p, height(&p)).unwrap();
        assert!(beside(&p));
        assert_eq!(b.panels.len(), 3);
        for t in b.text.iter().step_by(2) {
            assert_eq!(
                t.x + t.line.1.ceil() as u32,
                b.text[0].x + b.text[0].line.1.ceil() as u32
            );
        }
    }
}
