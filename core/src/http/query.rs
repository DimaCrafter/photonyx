#[derive(Debug, PartialEq)]
pub struct QueryPair {
    pub name: String,
    pub value: String,
}

/// Decoded parameters in the order of the URL
#[derive(Debug)]
pub struct QueryPairs(Vec<QueryPair>);

impl QueryPairs {
    pub fn parse(query: &str) -> Self {
        let pairs = query
            .split('&')
            .filter(|part| !part.is_empty())
            .map(|part| {
                let (name, value) = part.split_once('=').unwrap_or((part, ""));
                return QueryPair {
                    name: decode(name),
                    value: decode(value),
                };
            })
            .collect();

        return QueryPairs(pairs);
    }

    /// The first value of `name`
    pub fn get(&self, name: &str) -> Option<&str> {
        return self
            .0
            .iter()
            .find(|pair| pair.name == name)
            .map(|pair| pair.value.as_str());
    }

    pub fn at(&self, index: usize) -> Option<&QueryPair> {
        return self.0.get(index);
    }

    pub fn len(&self) -> usize {
        return self.0.len();
    }
}

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut result = Vec::with_capacity(bytes.len());
    let mut i = 0;

    while i < bytes.len() {
        if let Some(byte) = decode_escape(&bytes[i..]) {
            result.push(byte);
            i += 3;
            continue;
        }

        result.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }

    return String::from_utf8_lossy(&result).into_owned();
}

fn decode_escape(bytes: &[u8]) -> Option<u8> {
    let [b'%', high, low, ..] = *bytes else {
        return None;
    };

    return Some(hex_digit(high)? << 4 | hex_digit(low)?);
}

fn hex_digit(byte: u8) -> Option<u8> {
    return (byte as char).to_digit(16).map(|digit| digit as u8);
}

#[cfg(test)]
mod tests {
    use super::{decode, QueryPairs};

    fn pairs(query: &str) -> Vec<(String, String)> {
        return QueryPairs::parse(query)
            .0
            .into_iter()
            .map(|pair| (pair.name, pair.value))
            .collect();
    }

    fn pair(name: &str, value: &str) -> (String, String) {
        return (name.to_owned(), value.to_owned());
    }

    #[test]
    fn splits_pairs() {
        assert_eq!(pairs(""), []);
        assert_eq!(pairs("&&"), []);
        assert_eq!(
            pairs("a=1&b=&c&&d=x=y&=z&a=2"),
            [
                pair("a", "1"),
                pair("b", ""),
                pair("c", ""),
                pair("d", "x=y"),
                pair("", "z"),
                pair("a", "2"),
            ]
        );
    }

    #[test]
    fn decodes_after_splitting() {
        assert_eq!(pairs("a%3Db=1%262"), [pair("a=b", "1&2")]);
    }

    #[test]
    fn decodes_text() {
        assert_eq!(decode("%D1%87%d0%b0%D0%B9+x%2B1"), "чай x+1");
        assert_eq!(decode("%2541"), "%41");
        assert_eq!(decode("a%00b"), "a\0b");
    }

    #[test]
    fn keeps_invalid_escapes() {
        for text in ["%", "%4", "100%", "%zz", "%+1", "%ч"] {
            assert_eq!(decode(text), text.replace('+', " "));
        }
        assert_eq!(decode("%%41"), "%A");
    }

    #[test]
    fn replaces_invalid_utf8() {
        assert_eq!(decode("a%FFb"), "a\u{fffd}b");
    }

    #[test]
    fn get_takes_the_first_value() {
        let query = QueryPairs::parse("a=1&a=2&b");
        assert_eq!(query.get("a"), Some("1"));
        assert_eq!(query.get("b"), Some(""));
        assert_eq!(query.get("c"), None);
        assert_eq!(query.len(), 3);
        assert_eq!(query.at(1).map(|pair| pair.value.as_str()), Some("2"));
        assert_eq!(query.at(3), None);
    }
}
