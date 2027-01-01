//! Geometry in logical pixels. Signed coordinates always include the zero axis.
use super::*;
use std::f32::consts::{FRAC_PI_2, PI, TAU};
type Point = (f32, f32);
const LEFT: f32 = 138.;
const RIGHT: f32 = 639.;
const HEIGHT_PLOT: f32 = 244.;
const GRID: Color = [225, 234, 246];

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
fn label(b: &mut Banner, text: &str, center: Point, width: u32) -> Option<()> {
    let mut s = text.to_owned();
    let (glyphs, advance) = loop {
        let glyphs = letters(&s, 21)?;
        let advance: f32 = glyphs.iter().map(|g| g.advance).sum();
        if advance <= width as f32 {
            break (glyphs, advance);
        }
        s = s.trim_end_matches('…').to_string();
        s.pop()?;
        s.push('…')
    };
    b.text.push(Text {
        x: (center.0 - advance / 2.).clamp(26., PREVIEW as f32 - 26. - advance) as u32,
        y: center.1 as u32,
        size: 21,
        color: MUTED,
        line: (glyphs, advance),
    });
    Some(())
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
    let mut last = None;
    for v in [lo, 0, hi] {
        let r = ratio(v, (lo, hi));
        if v == 0 && lo != hi && lo != 0 && hi != 0 && !(0.115..=0.885).contains(&r) {
            continue;
        }
        if last == Some(v) {
            continue;
        }
        last = Some(v);
        label(
            b,
            &v.to_string(),
            if horizontal {
                (LEFT + r * (RIGHT - LEFT), y + 288.)
            } else {
                (79., y + (1. - r) * HEIGHT_PLOT + 7.)
            },
            102,
        )?;
    }
    if p.kind == Kind::Scatter {
        let (a, z) = xs(p);
        label(b, &a.to_string(), (LEFT, y + 285.), 108)?;
        label(b, &z.to_string(), (RIGHT, y + 285.), 108)?;
    } else {
        let step = (RIGHT - LEFT) / n as f32;
        for (i, s) in p.labels.iter().enumerate() {
            if horizontal {
                label(
                    b,
                    s,
                    (79., y + 7. + (i as f32 + 0.5) * HEIGHT_PLOT / n as f32),
                    101,
                )?;
            } else {
                let cx = LEFT + step * (i as f32 + 0.5);
                let width = step as u32 - 6;
                let fits = letters(s, 21)?.iter().map(|g| g.advance).sum::<f32>() <= width as f32;
                let count = if fits {
                    s.chars().count()
                } else {
                    s.chars()
                        .count()
                        .div_ceil(2)
                        .min((width / 22).max(1) as usize)
                };
                let first: String = s.chars().take(count).collect();
                label(b, &first, (cx, y + 282.), width)?;
                let rest: String = s.chars().skip(count).collect();
                if !rest.is_empty() {
                    label(b, &rest, (cx, y + 309.), width)?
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
    let center = (364., y + 146.);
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
                } else {
                    136.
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
    for i in 0..=4 {
        let r = i as f32 / 4.;
        let x = LEFT + (RIGHT - LEFT) * r;
        let yy = y + HEIGHT_PLOT * r;
        if sideways {
            stroke(img, (x, y), (x, y + HEIGHT_PLOT), 1., GRID)
        } else {
            stroke(img, (LEFT, yy), (RIGHT, yy), 1., GRID)
        }
    }
    let base = vertical(0);
    let axis = [147, 165, 190];
    if sideways {
        stroke(
            img,
            (horizontal(0), y),
            (horizontal(0), y + HEIGHT_PLOT),
            2.,
            axis,
        )
    } else {
        stroke(img, (LEFT, base), (RIGHT, base), 2., axis)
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
    let band = step * 0.72 / if stacks { 1. } else { p.series.len() as f32 };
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
                let offset = mid - 0.36 * step + if stacks { 0. } else { band * i as f32 };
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
            dot(img, curr, 4.5, color);
            previous = Some(curr)
        }
    }
}
pub(super) fn landscape(img: &mut RgbImage, top: u32, asset: Asset) {
    let (sky, cx) = match asset {
        Asset::Dawn => ([96, 133, 236], 90.),
        Asset::Lake => ([50, 175, 154], 170.),
        Asset::Sunset => ([229, 163, 82], 250.),
    };
    let scale = 560. / 360.;
    let origin = (84., top as f32);
    block(img, origin, (644., origin.1 + 215. * scale), sky);
    dot(
        img,
        (84. + cx * scale, origin.1 + 74. * scale),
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
                img.put_pixel(84 * SCALE + i, top * SCALE + j, Rgb([24, 53, 83]))
            }
        }
    }
}
