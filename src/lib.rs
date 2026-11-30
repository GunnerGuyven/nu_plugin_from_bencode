#![doc = include_str!("../README.md")]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(
    rust_2018_idioms,
    missing_docs,
    missing_debug_implementations,
    unused_lifetimes,
    unused_qualifications
)]

use nu_plugin::Plugin;
use nu_protocol::{Record, ShellError, Span, Value};

use bt_bencode::Value as BVal;

mod nu;

/// Converts between bencode data and Nu structured values.
#[derive(Debug, Default)]
pub struct FromBencodePlugin;

impl Plugin for FromBencodePlugin {
    fn commands(&self) -> Vec<Box<dyn nu_plugin::PluginCommand<Plugin = Self>>> {
        vec![
            Box::new(nu::FromBencodeCommand),
            Box::new(nu::ToBencodeCommand),
        ]
    }

    fn version(&self) -> String {
        env!("CARGO_PKG_VERSION").into()
    }
}

#[expect(clippy::result_large_err)]
fn convert_bencode_to_value(value: BVal, internal_span: Span) -> Result<Value, ShellError> {
    Ok(match value {
        BVal::Int(num) => match num {
            bt_bencode::value::Number::Signed(signed_num) => Value::int(signed_num, internal_span),
            bt_bencode::value::Number::Unsigned(unsigned_num) => i64::try_from(unsigned_num)
                .map(|val| Value::int(val, internal_span))
                .map_err(|_| {
                    ShellError::UnsupportedInput {
                        msg: "expected a compatible number".into(),
                        input: format!("{unsigned_num}"),
                        msg_span: internal_span,
                        // TODO: The span is not correct, but there isn't a way to get the span of a value today.
                        input_span: internal_span,
                    }
                })?,
        },
        BVal::ByteStr(byte_str) => match String::from_utf8(byte_str.into_vec()) {
            Ok(s) => Value::string(s, internal_span),
            Err(err) => Value::binary(err.into_bytes(), internal_span),
        },
        BVal::List(list) => Value::list(
            list.into_iter()
                .map(|val| convert_bencode_to_value(val, internal_span))
                .collect::<Result<Vec<_>, ShellError>>()?,
            internal_span,
        ),
        BVal::Dict(dict) => {
            let mut record = Record::new();
            for (key, value) in dict {
                let key = bencode_key_to_record_key(key.into_vec());
                let value = convert_bencode_to_value(value, internal_span)?;
                record.push(key, value);
            }

            Value::record(record, internal_span)
        }
    })
}

/// Converts a byte slice into a [`Value`].
///
/// A dictionary key whose text is UTF-8 and does not start with `hex:` becomes
/// that record key. Every other key, including a UTF-8 key that already starts
/// with `hex:`, becomes `hex:` plus the lowercase hex of its raw bytes.
///
/// # Errors
///
/// Returns an error if the input is not valid bencode data.
#[expect(clippy::result_large_err)]
pub fn from_bytes_to_value(input: &[u8], head: Span) -> Result<Value, ShellError> {
    let value = bt_bencode::from_slice(input).map_err(|_e| ShellError::CantConvert {
        to_type: "bencode data".into(),
        from_type: "binary".into(),
        span: head,
        help: None,
    })?;
    convert_bencode_to_value(value, head)
}

#[expect(clippy::result_large_err)]
fn convert_value_to_bencode(nu_val: &Value) -> Result<BVal, ShellError> {
    // Handle just enough to round trip: from bencode |to bencode
    match nu_val {
        Value::Int { val, .. } => Ok(BVal::Int((*val).into())),
        Value::String { val, .. } => Ok(BVal::ByteStr(val.clone().into())),
        Value::Binary { val, .. } => Ok(BVal::ByteStr(val.as_slice().into())),
        Value::List { vals, .. } => Ok(BVal::List(
            vals.iter()
                .map(convert_value_to_bencode)
                .collect::<Result<_, _>>()?,
        )),
        Value::Record { val, .. } => Ok(BVal::Dict(
            val.iter()
                .map(|(k, v)| {
                    let key = record_key_to_bencode_key(k, nu_val.span())?;
                    let value = convert_value_to_bencode(v)?;
                    Ok((key, value))
                })
                .collect::<Result<_, ShellError>>()?,
        )),
        _ => Err(ShellError::CantConvert {
            to_type: "bencode data".into(),
            from_type: "nu value".into(),
            span: nu_val.span(),
            help: None,
        }),
    }
}

/// Nu value, to bt_bencode value, to vec.
///
/// A record key that starts with `hex:` is hex-decoded back to the original
/// bencode key bytes. Hex digits may be either case. Any other record key is
/// encoded as its UTF-8 bytes.
///
/// # Errors
///
/// Returns an error if a value cannot be represented as bencode, or if a
/// record key starts with `hex:` and the rest is not an even number of
/// hexadecimal digits.
#[expect(clippy::result_large_err)]
pub fn from_value_to_bytes(nu_val: &Value, span: Span) -> Result<Vec<u8>, ShellError> {
    let bt_val = convert_value_to_bencode(nu_val)?;
    bt_bencode::to_vec(&bt_val).map_err(|_e| ShellError::CantConvert {
        to_type: "binary".into(),
        from_type: "bencode data".into(),
        span,
        help: None,
    })
}

/// Prefix for a record key that stores the hex of the original bencode key bytes.
const HEX_KEY_PREFIX: &str = "hex:";

const BAD_HEX_KEY: &str =
    "a record key starting with \"hex:\" must continue with an even number of hexadecimal digits";

fn bencode_key_to_record_key(bytes: Vec<u8>) -> String {
    match String::from_utf8(bytes) {
        Ok(text) if !text.starts_with(HEX_KEY_PREFIX) => text,
        Ok(text) => hex_key(text.as_bytes()),
        Err(err) => hex_key(&err.into_bytes()),
    }
}

fn hex_key(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut key = String::with_capacity(HEX_KEY_PREFIX.len() + bytes.len() * 2);
    key.push_str(HEX_KEY_PREFIX);
    for byte in bytes {
        key.push(DIGITS[(byte >> 4) as usize] as char);
        key.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    key
}

#[expect(clippy::result_large_err)]
fn record_key_to_bencode_key(key: &str, span: Span) -> Result<bt_bencode::ByteString, ShellError> {
    match key.strip_prefix(HEX_KEY_PREFIX) {
        Some(hex) => {
            let bytes = decode_hex(hex).ok_or_else(|| ShellError::CantConvert {
                to_type: "bencode key".into(),
                from_type: "record key".into(),
                span,
                help: Some(BAD_HEX_KEY.into()),
            })?;
            Ok(bt_bencode::ByteString::from(bytes))
        }
        None => Ok(bt_bencode::ByteString::from(key)),
    }
}

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(text.len() / 2);
    let mut index = 0;
    while index < bytes.len() {
        let hi = hex_digit(bytes[index])?;
        let lo = hex_digit(bytes[index + 1])?;
        out.push((hi << 4) | lo);
        index += 2;
    }
    Some(out)
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn dict_bytes(entries: Vec<(bt_bencode::ByteString, BVal)>) -> Vec<u8> {
        let dict = BVal::Dict(entries.into_iter().collect::<BTreeMap<_, _>>());
        bt_bencode::to_vec(&dict).unwrap()
    }

    fn record_of(bytes: &[u8]) -> (Record, Span) {
        let span = Span::new(0, bytes.len());
        let value = from_bytes_to_value(bytes, span).unwrap();
        match value {
            Value::Record { val, .. } => (val.into_owned(), span),
            _ => panic!("expected a record"),
        }
    }

    fn assert_bad_hex_key(key: &str) {
        let span = Span::new(0, 0);
        let mut record = Record::new();
        record.push(key, Value::string("ok", span));
        match from_value_to_bytes(&Value::record(record, span), span).unwrap_err() {
            ShellError::CantConvert {
                help: Some(help), ..
            } => assert_eq!(help, BAD_HEX_KEY, "{key}"),
            err => panic!("{key} produced {err:?}"),
        }
    }

    #[test]
    fn simple_decode() -> Result<(), bt_bencode::Error> {
        let bencode_bytes = bt_bencode::to_vec(&BVal::from("hello world"))?;
        assert_eq!(bencode_bytes.len(), 14, "{bencode_bytes:?}");

        let internal_span = Span::new(0, bencode_bytes.len());
        let nu_value = from_bytes_to_value(&bencode_bytes, internal_span).unwrap();
        let expected = Value::string("hello world", internal_span);
        assert_eq!(nu_value, expected);

        Ok(())
    }

    #[test]
    fn binary_dict_key_round_trips() {
        let root = [
            0x00, 0x1c, 0xed, 0xdc, 0x73, 0x35, 0xe3, 0x2d, 0x2f, 0xa8, 0x66, 0x17, 0xf8, 0x7b,
            0xf4, 0x7c, 0x54, 0xf1, 0xdb, 0x0e, 0x1b, 0xec, 0xce, 0xb1, 0xec, 0xe1, 0x49, 0x65,
            0x65, 0xbf, 0xf4, 0x66,
        ];
        let bytes = dict_bytes(vec![(
            bt_bencode::ByteString::from(root.as_slice()),
            BVal::from("layer"),
        )]);
        let (record, span) = record_of(&bytes);
        let expected_key = "hex:001ceddc7335e32d2fa86617f87bf47c54f1db0e1becceb1ece1496565bff466";
        assert_eq!(
            record.get(expected_key),
            Some(&Value::string("layer", span))
        );

        let encoded = from_value_to_bytes(&Value::record(record, span), span).unwrap();
        assert_eq!(encoded, bytes);
    }

    #[test]
    fn utf8_dict_key_stays_text() {
        let bytes = dict_bytes(vec![(
            bt_bencode::ByteString::from("info"),
            BVal::from("name"),
        )]);
        let (record, span) = record_of(&bytes);
        assert_eq!(record.get("info"), Some(&Value::string("name", span)));
        assert!(record.get(hex_key(b"info")).is_none());

        let encoded = from_value_to_bytes(&Value::record(record, span), span).unwrap();
        assert_eq!(encoded, bytes);
    }

    #[test]
    fn utf8_key_with_hex_prefix_round_trips() {
        let bytes = dict_bytes(vec![(
            bt_bencode::ByteString::from("hex:zz"),
            BVal::from("ok"),
        )]);
        let (record, span) = record_of(&bytes);
        let expected_key = "hex:6865783a7a7a"; // "hex:zz" is 68 65 78 3a 7a 7a
        assert_eq!(record.get(expected_key), Some(&Value::string("ok", span)));
        assert!(record.get("hex:zz").is_none());

        let encoded = from_value_to_bytes(&Value::record(record, span), span).unwrap();
        assert_eq!(encoded, bytes);
    }

    #[test]
    fn invalid_hex_record_key_errors() {
        assert_bad_hex_key("hex:zz");
        assert_bad_hex_key("hex:a");
    }

    #[test]
    fn uppercase_hex_record_key_decodes() {
        let span = Span::new(0, 0);
        let mut record = Record::new();
        record.push("hex:AB", Value::string("ok", span));
        let bytes = from_value_to_bytes(&Value::record(record, span), span).unwrap();
        let (record, span) = record_of(&bytes);
        assert_eq!(record.get("hex:ab"), Some(&Value::string("ok", span)));
        assert!(record.get("hex:AB").is_none());
    }
}
