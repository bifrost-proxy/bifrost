//! Bounded SRS v1/v2 reader for unions of domain and destination rules. Unknown
//! item types must fail the whole set, never invert a partial result.
use super::*;
use std::collections::{HashSet, VecDeque};
const MAX: usize = 8 * 1024 * 1024;
#[derive(Default)]
pub(super) struct Geo {
    exact: HashSet<String>,
    suffix: HashSet<String>,
    keywords: Vec<String>,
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
    fn domains(&mut self, r: &mut Reader<'_>, budget: &mut usize) -> io::Result<()> {
        if r.byte()? != 0 {
            return Err(bad());
        }
        let leaves = r.array(8)?;
        let edges = r.array(8)?;
        let labels = r.array(1)?;
        let mut queue = VecDeque::from([String::new()]);
        let (mut pos, mut node) = (0, 0);
        while let Some(domain) = queue.pop_front() {
            if bit(leaves, node)? {
                if let Some(root) = domain.strip_prefix('\n') {
                    self.exact.insert(root.into());
                    self.suffix.insert(format!(".{root}"));
                } else if let Some(s) = domain.strip_prefix('\r') {
                    self.suffix.insert(s.into());
                } else {
                    self.exact.insert(domain.clone());
                }
            }
            while !bit(edges, pos)? {
                let ch = *labels.get(pos - node).ok_or_else(bad)?;
                *budget = budget.checked_sub(domain.len() + 1).ok_or_else(bad)?;
                if !ch.is_ascii() || domain.len() >= 255 || queue.len() > 150_000 {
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
        let [b'S', b'R', b'S', 1 | 2, raw @ ..] = input else {
            return Err(bad());
        };
        let mut data = Vec::new();
        let mut decoder = flate2::Decompress::new(true);
        let mut buf = [0u8; 16384];
        loop {
            let offset = decoder.total_in() as usize;
            let status =
                decoder.decompress(&raw[offset..], &mut buf, flate2::FlushDecompress::None)?;
            let written = decoder.total_out() as usize - data.len();
            if data.len() + written > MAX {
                return Err(bad());
            }
            data.extend_from_slice(&buf[..written]);
            if status == flate2::Status::StreamEnd {
                if decoder.total_in() as usize != raw.len() {
                    return Err(bad());
                }
                break;
            }
            if written == 0 && offset == decoder.total_in() as usize {
                return Err(bad());
            }
        }
        let mut r = Reader(&data);
        let count = r.count()?;
        if !(1..=4096).contains(&count) {
            return Err(bad());
        }
        let mut geo = Self::default();
        let mut budget = MAX;
        for _ in 0..count {
            if r.byte()? != 0 {
                return Err(bad());
            }
            let mut seen = false;
            loop {
                match r.byte()? {
                    2 => geo.domains(&mut r, &mut budget)?,
                    3 => {
                        let n = r.count()?;
                        if n + geo.keywords.len() > 4096 {
                            return Err(bad());
                        }
                        for _ in 0..n {
                            let word = std::str::from_utf8(r.array(1)?).map_err(|_| bad())?;
                            if word.is_empty() || word.len() > 255 {
                                return Err(bad());
                            }
                            geo.keywords.push(word.into());
                        }
                    }
                    4 => {
                        let count = r.count()?;
                        if count + geo.patterns.len() > 512 {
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
                        if n > 150_000 - geo.ranges.len() as u64 {
                            return Err(bad());
                        }
                        for _ in 0..n {
                            let (a, b) = (r.addr()?, r.addr()?);
                            if a > b || a.is_ipv4() != b.is_ipv4() {
                                return Err(bad());
                            }
                            geo.ranges.push((a, b))
                        }
                    }
                    255 if seen && r.byte()? == 0 => break,
                    _ => return Err(bad()),
                }
                seen = true;
            }
        }
        if !r.0.is_empty() {
            return Err(bad());
        }
        // Overlapping CIDRs in separate rules must remain searchable by end.
        geo.ranges.sort_unstable();
        let mut merged: Vec<(IpAddr, IpAddr)> = Vec::new();
        for (lo, hi) in geo.ranges {
            if let Some((_, end)) = merged.last_mut().filter(|(_, end)| lo <= *end) {
                *end = (*end).max(hi);
            } else {
                merged.push((lo, hi))
            }
        }
        geo.ranges = merged;
        Ok(geo)
    }
    pub fn matches(&self, name: &str, ip: IpAddr) -> bool {
        let i = self.ranges.partition_point(|(start, _)| *start <= ip);
        i > 0 && ip <= self.ranges[i - 1].1
            || !name.is_empty()
                && (self.exact.contains(name)
                    || name
                        .match_indices('.')
                        .any(|(i, _)| self.suffix.contains(&name[i..]))
                    || self.keywords.iter().any(|k| name.contains(k))
                    || self.patterns.iter().any(|p| p.is_match(name)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn encode(raw: &[u8]) -> Vec<u8> {
        let mut z =
            flate2::write::ZlibEncoder::new(b"SRS\x02".to_vec(), flate2::Compression::default());
        z.write_all(raw).unwrap();
        z.finish().unwrap()
    }
    #[test]
    fn generated_suffix_keyword_and_range_union() {
        // sing-box 1.14.11 rule-set compile, suffix test.invalid, keyword red and 192.0.2.0/24.
        let mut bytes = vec![3, 0, 2, 0, 1];
        bytes.extend(0x2000u64.to_be_bytes());
        bytes.push(1);
        bytes.extend(0x06aaaaaau64.to_be_bytes());
        bytes.extend(b"\x0ddilavni.tset\n\xff\x00\x00\x03\x01\x03red\xff\x00\x00\x06\x01");
        bytes.extend(1u64.to_be_bytes());
        bytes.extend([4, 192, 0, 2, 0, 4, 192, 0, 2, 255, 255, 0]);
        let mut encoded = encode(&bytes);
        let geo = Geo::parse(&encoded).unwrap();
        for end in 0..encoded.len() {
            assert!(Geo::parse(&encoded[..end]).is_err());
        }
        encoded.push(0);
        assert!(Geo::parse(&encoded).is_err());
        let ip = "192.0.3.0".parse().unwrap();
        for host in ["test.invalid", "a.test.invalid", "redwood.net"] {
            assert!(geo.matches(host, ip))
        }
        assert!(!geo.matches("nottest.invalid", ip));
        assert!(geo.matches("", "192.0.2.250".parse().unwrap()));
        for i in 0..bytes.len() {
            assert!(Geo::parse(&encode(&bytes[..i])).is_err())
        }
        *bytes.last_mut().unwrap() = 1;
        assert!(Geo::parse(&encode(&bytes)).is_err());
        for b in [
            &[1, 0, 3, 1, 0][..],
            &[1, 0, 3, 129, 32],
            &[1, 0, 3, 1, 1, 1, 255, 0, 2],
        ] {
            assert!(Geo::parse(&encode(b)).is_err());
        }
    }

    #[test]
    fn regex_and_invalid_block_limits() {
        let mut raw = encode(b"\x01\x00\x04\x01\x04^abc\xff\x00");
        raw[3] = 1;
        let geo = Geo::parse(&raw).unwrap();
        let ip = "192.0.2.1".parse().unwrap();
        assert!(geo.matches("abc.test", ip));
        assert!(!geo.matches("zabc.test", ip));
        for b in [
            &[0][..],
            &[1, 1],
            &[1, 0, 4, 129, 4],
            &[1, 0, 4, 1, 1, b'['],
            &[1, 0, 6, 0],
            &[1, 0, 2, 1],
        ] {
            assert!(Geo::parse(&encode(b)).is_err());
        }
    }
    #[test]
    fn overlap_does_not_hide_wider_ranges() {
        let mut b = vec![2];
        for (a, z) in [(0, 255), (4, 6)] {
            b.extend([0, 6, 1]);
            b.extend(1u64.to_be_bytes());
            b.extend([4, 192, 0, 2, a, 4, 192, 0, 2, z, 255, 0])
        }
        let set = Geo::parse(&encode(&b)).unwrap();
        assert!(set.matches("", "192.0.2.20".parse().unwrap()));
    }
}
