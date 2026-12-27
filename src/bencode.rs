//! Decodificador bencode sem cópias. Guarda o trecho bruto de cada valor de
//! dicionário porque o info-hash é calculado sobre os bytes originais.
use anyhow::{Result, bail, ensure};

#[derive(Debug, Clone)]
pub enum Value<'a> {
    Int(i64),
    Bytes(&'a [u8]),
    List(Vec<Value<'a>>),
    Dict(Vec<Entry<'a>>),
}

#[derive(Debug, Clone)]
pub struct Entry<'a> {
    pub key: &'a [u8],
    pub value: Value<'a>,
    pub raw: &'a [u8],
}

impl<'a> Value<'a> {
    pub fn entry(&self, key: &str) -> Option<&Entry<'a>> {
        match self {
            Value::Dict(d) => d.iter().find(|e| e.key == key.as_bytes()),
            _ => None,
        }
    }
    pub fn get(&self, key: &str) -> Option<&Value<'a>> {
        self.entry(key).map(|e| &e.value)
    }
    pub fn int(&self) -> Option<i64> {
        match self {
            Value::Int(i) => Some(*i),
            _ => None,
        }
    }
    pub fn bytes(&self) -> Option<&'a [u8]> {
        match self {
            Value::Bytes(b) => Some(b),
            _ => None,
        }
    }
    pub fn text(&self) -> Option<String> {
        self.bytes().map(|b| String::from_utf8_lossy(b).into_owned())
    }
    pub fn list(&self) -> &[Value<'a>] {
        match self {
            Value::List(l) => l,
            _ => &[],
        }
    }
}

pub fn decode(data: &[u8]) -> Result<Value<'_>> {
    Ok(decode_prefix(data)?.0)
}

/// Decodifica um valor no início de `data` e informa quantos bytes ele ocupou.
pub fn decode_prefix(data: &[u8]) -> Result<(Value<'_>, usize)> {
    let mut pos = 0;
    let v = parse(data, &mut pos, 0)?;
    Ok((v, pos))
}

fn number(d: &[u8], pos: &mut usize, end: u8) -> Result<i64> {
    let Some(len) = d[*pos..].iter().take(24).position(|b| *b == end) else {
        bail!("bencode: número sem fim");
    };
    let n = std::str::from_utf8(&d[*pos..*pos + len])?.parse()?;
    *pos += len + 1;
    Ok(n)
}

fn string<'a>(d: &'a [u8], pos: &mut usize) -> Result<&'a [u8]> {
    let n = number(d, pos, b':')?;
    ensure!(n >= 0 && n as u64 <= (d.len() - *pos) as u64, "bencode: texto truncado");
    let s = &d[*pos..*pos + n as usize];
    *pos += n as usize;
    Ok(s)
}

fn parse<'a>(d: &'a [u8], pos: &mut usize, depth: usize) -> Result<Value<'a>> {
    ensure!(depth < 64, "bencode: aninhamento excessivo");
    match d.get(*pos) {
        Some(b'i') => {
            *pos += 1;
            Ok(Value::Int(number(d, pos, b'e')?))
        }
        Some(b'0'..=b'9') => Ok(Value::Bytes(string(d, pos)?)),
        Some(b'l') => {
            *pos += 1;
            let mut l = Vec::new();
            while d.get(*pos) != Some(&b'e') {
                l.push(parse(d, pos, depth + 1)?);
            }
            *pos += 1;
            Ok(Value::List(l))
        }
        Some(b'd') => {
            *pos += 1;
            let mut m = Vec::new();
            while d.get(*pos) != Some(&b'e') {
                ensure!(matches!(d.get(*pos), Some(b'0'..=b'9')), "bencode: chave inválida");
                let key = string(d, pos)?;
                let start = *pos;
                let value = parse(d, pos, depth + 1)?;
                m.push(Entry { key, value, raw: &d[start..*pos] });
            }
            *pos += 1;
            Ok(Value::Dict(m))
        }
        _ => bail!("bencode: dados inválidos"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn le_estruturas() {
        let v = decode(b"d3:fooi-7e4:listl2:abi3eee").unwrap();
        assert_eq!(v.get("foo").unwrap().int(), Some(-7));
        assert_eq!(v.get("list").unwrap().list()[0].bytes(), Some(&b"ab"[..]));
        assert_eq!(v.entry("list").unwrap().raw, b"l2:abi3ee");
    }

    #[test]
    fn recusa_lixo_sem_travar() {
        for bad in [&b""[..], b"i12", b"9:abc", b"d3:foo", b"l", b"-1:a", b"99999999999999999999:a", b"di1ei2ee"] {
            assert!(decode(bad).is_err(), "{bad:?}");
        }
        assert!(decode(&vec![b'l'; 100_000]).is_err());
    }
}
