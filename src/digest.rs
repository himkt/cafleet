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
mod tests {
    use super::*;

    #[test]
    fn canonical_json_sorts_objects_inside_arrays() {
        let value = serde_json::json!({"界": [{"z": true, "a": "雪\n"}], "a": null});
        assert_eq!(
            canonical_json(&value),
            r#"{"a":null,"界":[{"a":"雪\n","z":true}]}"#
        );
    }
}
