use serde_json::Value;
use sha2::Digest;
use sha2::Sha256;
use std::fmt::Write;

pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(encoded, "{byte:02x}").expect("writing to a String is infallible");
    }
    encoded
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    #[cfg(test)]
    test_support::SHA256_COUNT.set(test_support::SHA256_COUNT.get() + 1);
    hex(&Sha256::digest(bytes))
}

pub(crate) fn canonical_json(value: &Value) -> String {
    canonical_json_in_place(&mut value.clone())
}

pub(crate) fn canonical_json_in_place(value: &mut Value) -> String {
    value.sort_all_objects();
    serde_json::to_string(value).expect("JSON value serializes")
}

#[cfg(test)]
pub(crate) mod test_support {
    use crate::digest::hex;
    use sha2::Digest;
    use sha2::Sha256;

    thread_local! {
        pub(crate) static SHA256_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    pub(crate) fn sha256_file_hex(path: &std::path::Path) -> std::io::Result<String> {
        use std::io::Read;
        let mut file = std::fs::File::open(path)?;
        let mut hash = Sha256::new();
        let mut bytes = [0; 65536];
        loop {
            let count = file.read(&mut bytes)?;
            if count == 0 {
                break;
            }
            hash.update(&bytes[..count]);
        }
        Ok(hex(&hash.finalize()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_json_sorts_nested_objects_and_preserves_the_borrowed_encoding() {
        let ordinary = concat!(
            r#"{"界":[{"β":[[{"z":false,"a":null}]],"a":"雪\n\t\u0000\u001f\b\f\r\"\\/"},-385],"#,
            r#""a":[],"É":{}}"#,
        );
        let canonical = concat!(
            r#"{"a":[],"É":{},"界":[{"a":"雪\n\t\u0000\u001f\b\f\r\"\\/","#,
            r#""β":[[{"a":null,"z":false}]]},-385]}"#,
        );
        let value: Value = serde_json::from_str(ordinary).unwrap();
        let encoded = canonical_json(&value);
        assert_eq!(encoded, canonical);
        assert_eq!(value.to_string(), ordinary);
        assert_eq!(
            sha256_hex(encoded.as_bytes()),
            "0029005b223f43f594ee3ac6b511618cccbada3a9ed85215089162ed2379e742"
        );
    }

    #[test]
    fn hex_uses_two_lowercase_digits_per_byte() {
        assert_eq!(hex(&[0, 1, 10, 15, 16, 171, 255]), "00010a0f10abff");
    }
}
