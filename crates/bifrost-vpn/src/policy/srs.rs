//! Bounded SRS v1 reader for single geosite and geoip rules. Unknown
//! item types must fail the whole set, never invert a partial result.
use super::*;
use std::{
    collections::{HashSet, VecDeque},
    io::Read,
};
const MAX: usize = 8 * 1024 * 1024;
#[derive(Default)]
pub(super) struct Geo {
    exact: HashSet<String>,
    suffix: HashSet<String>,
    patterns: Vec<regex::Regex>,
    ranges: Vec<(IpAddr, IpAddr)>,
}
struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n).ok_or_else(bad)?;
        self.0 = b;
        Ok(a)
    }
    fn byte(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn count(&mut self) -> io::Result<usize> {
        let mut n = 0;
        for shift in [0, 7, 14, 21] {
            let v = self.byte()?;
            n |= usize::from(v & 127) << shift;
            if v < 128 {
                return Ok(n);
            }
        }
        Err(bad())
    }
    fn array(&mut self, unit: usize) -> io::Result<&'a [u8]> {
        let n = self.count()?;
        self.take(n * unit)
    }
    fn addr(&mut self) -> io::Result<IpAddr> {
        match self.array(1)? {
            a if a.len() == 4 => Ok(IpAddr::from(<[u8; 4]>::try_from(a).unwrap())),
            a if a.len() == 16 => Ok(IpAddr::from(<[u8; 16]>::try_from(a).unwrap())),
            _ => Err(bad()),
        }
    }
}
fn bit(data: &[u8], pos: usize) -> io::Result<bool> {
    Ok(data.get(pos / 64 * 8 + 7 - pos % 64 / 8).ok_or_else(bad)? & (1 << (pos % 8)) != 0)
}
impl Geo {
    fn domains(&mut self, r: &mut Reader<'_>) -> io::Result<()> {
        if r.byte()? != 0 {
            return Err(bad());
        }
        let leaves = r.array(8)?;
        let edges = r.array(8)?;
        let labels = r.array(1)?;
        let mut queue = VecDeque::from([String::new()]);
        let (mut pos, mut node, mut size) = (0, 0, 0);
        while let Some(domain) = queue.pop_front() {
            if bit(leaves, node)? {
                if let Some(s) = domain.strip_prefix('\r') {
                    self.suffix.insert(s.into());
                } else {
                    self.exact.insert(domain.clone());
                }
            }
            while !bit(edges, pos)? {
                let ch = *labels.get(pos - node).ok_or_else(bad)?;
                size += domain.len() + 1;
                if !ch.is_ascii() || domain.len() >= 255 || size > MAX || queue.len() > 150_000 {
                    return Err(bad());
                }
                queue.push_back(format!("{}{domain}", char::from(ch)));
                pos += 1;
            }
            pos += 1;
            node += 1;
        }
        if node != labels.len() + 1 {
            return Err(bad());
        }
        Ok(())
    }
    pub fn parse(input: &[u8]) -> io::Result<Self> {
        let raw = input.strip_prefix(b"SRS\x01").ok_or_else(bad)?;
        let mut data = Vec::new();
        flate2::read::ZlibDecoder::new(raw)
            .take(MAX as u64 + 1)
            .read_to_end(&mut data)?;
        if data.len() > MAX {
            return Err(bad());
        }
        let mut r = Reader(&data);
        if r.take(2)? != [1, 0] {
            return Err(bad());
        }
        let mut geo = Self::default();
        loop {
            match r.byte()? {
                2 => geo.domains(&mut r)?,
                4 => {
                    let count = r.count()?;
                    if count > 512 {
                        return Err(bad());
                    }
                    for _ in 0..count {
                        let pattern = std::str::from_utf8(r.array(1)?).map_err(|_| bad())?;
                        geo.patterns.push(
                            regex::RegexBuilder::new(pattern)
                                .size_limit(256 * 1024)
                                .build()
                                .map_err(|_| bad())?,
                        );
                    }
                }
                6 => {
                    if r.byte()? != 1 {
                        return Err(bad());
                    }
                    let n = u64::from_be_bytes(r.take(8)?.try_into().unwrap());
                    if n > 150_000 {
                        return Err(bad());
                    }
                    for _ in 0..n {
                        let (a, b) = (r.addr()?, r.addr()?);
                        if a > b || geo.ranges.last().is_some_and(|(_, end)| *end >= a) {
                            return Err(bad());
                        }
                        geo.ranges.push((a, b))
                    }
                }
                255 if r.0 == [0] => return Ok(geo),
                _ => return Err(bad()),
            }
        }
    }
    pub fn matches(&self, name: &str, ip: IpAddr) -> bool {
        let i = self.ranges.partition_point(|(start, _)| *start <= ip);
        i > 0 && ip <= self.ranges[i - 1].1
            || !name.is_empty()
                && (self.exact.contains(name)
                    || name
                        .match_indices('.')
                        .any(|(i, _)| self.suffix.contains(&name[i..]))
                    || self.patterns.iter().any(|p| p.is_match(name)))
    }
}
