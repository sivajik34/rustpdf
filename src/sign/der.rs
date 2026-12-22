//! Minimal DER encoding/decoding for CMS, X.509 and RFC 3161 structures.

pub(crate) mod tag {
    pub const BOOLEAN: u8 = 0x01;
    pub const INTEGER: u8 = 0x02;
    pub const OCTET_STRING: u8 = 0x04;
    pub const NULL: u8 = 0x05;
    pub const OID: u8 = 0x06;
    pub const SEQUENCE: u8 = 0x30;
    pub const SET: u8 = 0x31;
}

fn push_len(out: &mut Vec<u8>, len: usize) {
    if len < 0x80 {
        out.push(len as u8);
    } else {
        let bytes = len.to_be_bytes();
        let skip = bytes.iter().take_while(|b| **b == 0).count();
        out.push(0x80 | (bytes.len() - skip) as u8);
        out.extend_from_slice(&bytes[skip..]);
    }
}

pub(crate) fn tlv(t: u8, content: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(content.len() + 6);
    out.push(t);
    push_len(&mut out, content.len());
    out.extend_from_slice(content);
    out
}

pub(crate) fn seq(parts: &[&[u8]]) -> Vec<u8> {
    tlv(tag::SEQUENCE, &parts.concat())
}

pub(crate) fn set(parts: &[&[u8]]) -> Vec<u8> {
    tlv(tag::SET, &parts.concat())
}

/// DER `SET OF`: elements sorted by their encodings.
pub(crate) fn set_of_sorted(mut parts: Vec<Vec<u8>>) -> Vec<u8> {
    parts.sort();
    tlv(tag::SET, &parts.concat())
}

/// Context-specific constructed tag `[n]` (used for EXPLICIT and for IMPLICIT constructed types).
pub(crate) fn context(n: u8, content: &[u8]) -> Vec<u8> {
    tlv(0xA0 | n, content)
}

pub(crate) fn null() -> Vec<u8> {
    vec![tag::NULL, 0]
}

pub(crate) fn boolean(v: bool) -> Vec<u8> {
    tlv(tag::BOOLEAN, &[if v { 0xFF } else { 0 }])
}

pub(crate) fn octet_string(v: &[u8]) -> Vec<u8> {
    tlv(tag::OCTET_STRING, v)
}

/// An unsigned big-endian integer.
pub(crate) fn uint(be: &[u8]) -> Vec<u8> {
    let start = be
        .iter()
        .take_while(|b| **b == 0)
        .count()
        .min(be.len().saturating_sub(1));
    let mut c = be[start..].to_vec();
    if c.is_empty() {
        c.push(0);
    }
    if c[0] & 0x80 != 0 {
        c.insert(0, 0);
    }
    tlv(tag::INTEGER, &c)
}

pub(crate) fn small_uint(v: u64) -> Vec<u8> {
    uint(&v.to_be_bytes())
}

pub(crate) fn oid(dotted: &str) -> Vec<u8> {
    let arcs: Vec<u64> = dotted
        .split('.')
        .map(|s| s.parse().expect("valid OID literal"))
        .collect();
    let mut c = vec![(arcs[0] * 40 + arcs[1]) as u8];
    for &arc in &arcs[2..] {
        let mut chunk = vec![(arc & 0x7F) as u8];
        let mut v = arc >> 7;
        while v > 0 {
            chunk.push(0x80 | (v & 0x7F) as u8);
            v >>= 7;
        }
        chunk.reverse();
        c.extend(chunk);
    }
    tlv(tag::OID, &c)
}

pub(crate) fn algorithm(oid_str: &str, params_null: bool) -> Vec<u8> {
    if params_null {
        seq(&[&oid(oid_str), &null()])
    } else {
        seq(&[&oid(oid_str)])
    }
}

/// A decoded TLV element.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Tlv<'a> {
    pub tag: u8,
    pub content: &'a [u8],
    /// The full encoding, header included.
    pub raw: &'a [u8],
}

/// Read one DER element. Returns it and the remaining input.
pub(crate) fn read(input: &[u8]) -> Option<(Tlv<'_>, &[u8])> {
    let t = *input.first()?;
    if t & 0x1F == 0x1F {
        return None; // high tag numbers are not used by the structures we read
    }
    let first = *input.get(1)? as usize;
    let (len, hdr) = if first < 0x80 {
        (first, 2)
    } else {
        let n = first & 0x7F;
        if n == 0 || n > 8 {
            return None; // indefinite length (BER) or absurd
        }
        let mut len = 0usize;
        for i in 0..n {
            len = len
                .checked_mul(256)?
                .checked_add(*input.get(2 + i)? as usize)?;
        }
        (len, 2 + n)
    };
    let end = hdr.checked_add(len)?;
    if end > input.len() {
        return None;
    }
    Some((
        Tlv {
            tag: t,
            content: &input[hdr..end],
            raw: &input[..end],
        },
        &input[end..],
    ))
}

/// All elements inside a constructed element's content.
pub(crate) fn children(mut content: &[u8]) -> Option<Vec<Tlv<'_>>> {
    let mut out = Vec::new();
    while !content.is_empty() {
        let (t, rest) = read(content)?;
        out.push(t);
        content = rest;
    }
    Some(out)
}

pub(crate) fn oid_string(content: &[u8]) -> String {
    let mut arcs: Vec<u64> = Vec::new();
    let mut v = 0u64;
    for (i, b) in content.iter().enumerate() {
        v = (v << 7) | (b & 0x7F) as u64;
        if b & 0x80 == 0 {
            if arcs.is_empty() && i < content.len() {
                let (a, b2) = if v < 40 {
                    (0, v)
                } else if v < 80 {
                    (1, v - 40)
                } else {
                    (2, v - 80)
                };
                arcs.push(a);
                arcs.push(b2);
            } else {
                arcs.push(v);
            }
            v = 0;
        }
    }
    arcs.iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(".")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oid_round_trip() {
        for o in [
            "1.2.840.113549.1.7.2",
            "2.16.840.1.101.3.4.2.1",
            "1.2.840.113549.1.9.16.2.47",
        ] {
            let enc = oid(o);
            let (t, _) = read(&enc).unwrap();
            assert_eq!(oid_string(t.content), o);
        }
        assert_eq!(
            oid("1.2.840.113549.1.1.1"),
            [6, 9, 0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 1, 1, 1]
        );
    }

    #[test]
    fn long_lengths() {
        let big = vec![7u8; 300];
        let enc = octet_string(&big);
        assert_eq!(&enc[..4], &[4, 0x82, 0x01, 0x2C]);
        let (t, rest) = read(&enc).unwrap();
        assert_eq!(t.content.len(), 300);
        assert!(rest.is_empty());
    }

    #[test]
    fn integers() {
        assert_eq!(small_uint(0), [2, 1, 0]);
        assert_eq!(small_uint(128), [2, 2, 0, 128]);
        assert_eq!(uint(&[0, 0, 5]), [2, 1, 5]);
    }
}
