// Copyright 2022 houseme
//
// Licensed under the Apache License, Version 2.0 <LICENSE-APACHE or
// http://www.apache.org/licenses/LICENSE-2.0> or the MIT license
// <LICENSE-MIT or http://opensource.org/licenses/MIT>, at your
// option. This file may not be copied, modified, or distributed
// except according to those terms.

//! Encoding wire-format, input validation, and round-trip regression tests.

use proptest::prelude::*;
use snowflake_me::{DecomposedSnowflake, SnowflakeId};

#[test]
fn encodings_preserve_known_wire_values() {
    for (raw, base32, base36, base58, base64) in [
        (0, "y", "0", "1", "AAAAAAAAAAA="),
        (1, "b", "1", "2", "AAAAAAAAAAE="),
        (31, "9", "v", "x", "AAAAAAAAAB8="),
        (32, "by", "w", "y", "AAAAAAAAACA="),
        (35, "bd", "z", "B", "AAAAAAAAACM="),
        (36, "br", "10", "C", "AAAAAAAAACQ="),
        (57, "b3", "1l", "Z", "AAAAAAAAADk="),
        (58, "b4", "1m", "21", "AAAAAAAAADo="),
        (123_456_789, "dizuei", "21i3v9", "bUKpk", "AAAAAAdbzRU="),
        (
            1 << 63,
            "eyyyyyyyyyyyy",
            "1y2p0ij32e8e8",
            "npL6MjP8Qfd",
            "gAAAAAAAAAA=",
        ),
        (
            u64::MAX,
            "x999999999999",
            "3w5e11264sgsf",
            "JPwcyDCgEup",
            "//////////8=",
        ),
    ] {
        let id = SnowflakeId::new(raw);
        assert_eq!(id.base32(), base32, "base32 for {raw}");
        assert_eq!(id.base36(), base36, "base36 for {raw}");
        assert_eq!(id.base58(), base58, "base58 for {raw}");
        assert_eq!(id.base64(), base64, "base64 for {raw}");
        assert_eq!(SnowflakeId::from_base32(base32).unwrap(), id);
        assert_eq!(SnowflakeId::from_base36(base36).unwrap(), id);
        assert_eq!(SnowflakeId::from_base58(base58).unwrap(), id);
        assert_eq!(SnowflakeId::from_base64(base64).unwrap(), id);
    }
}

#[test]
fn decomposed_encodings_preserve_the_original_id() {
    for raw in [0, 42, (1 << 53) + 1, i64::MAX as u64] {
        let parts = DecomposedSnowflake::decompose(raw, 41, 12, 5, 5);
        let id = SnowflakeId::new(raw);
        assert_eq!(parts.to_id(), id);
        assert_eq!(SnowflakeId::from(&parts), id);
        assert_eq!(parts.elapsed_millis(), raw >> 22);
        assert_eq!(parts.int64(), raw as i64);
        assert_eq!(parts.int_bytes(), raw.to_be_bytes());
        assert_eq!(parts.bytes(), raw.to_string().as_bytes());
        assert_eq!(parts.string(), raw.to_string());
        assert_eq!(parts.base2(), id.base2());
        assert_eq!(parts.hex(), id.hex());
        assert_eq!(parts.base32(), id.base32());
        assert_eq!(parts.base36(), id.base36());
        assert_eq!(parts.base58(), id.base58());
        assert_eq!(parts.base64(), id.base64());
    }
    let parts = DecomposedSnowflake::decompose(42, 41, 12, 5, 5);
    assert_eq!(
        parts.to_string(),
        "id=42, time=0, data_center=0, machine=0, seq=42"
    );
}

#[test]
fn decimal_and_hex_parsing_reject_invalid_and_out_of_range_ids() {
    for input in [
        "",
        "0x",
        "0X-",
        "0xg",
        "-1",
        "18446744073709551616",
        "0x10000000000000000",
    ] {
        assert!(input.parse::<SnowflakeId>().is_err(), "{input:?}");
    }
}

#[test]
fn positional_decoders_reject_empty_invalid_and_overflowing_inputs() {
    for input in ["", "+1", "-1", "A", "1 ", "🙂", "3w5e11264sgsg"] {
        assert!(SnowflakeId::from_base36(input).is_err(), "{input:?}");
    }
    for input in [
        "",
        "0",
        "B",
        "🙂",
        "by\n",
        "oyyyyyyyyyyyy",
        "99999999999999",
    ] {
        assert!(
            SnowflakeId::from_base32(input).is_err(),
            "unexpectedly accepted base32 {input:?}"
        );
    }
    for input in [
        "",
        "0",
        "O",
        "I",
        "l",
        "🙂",
        "21 ",
        "JPwcyDCgEuq",
        "ZZZZZZZZZZZZ",
    ] {
        assert!(
            SnowflakeId::from_base58(input).is_err(),
            "unexpectedly accepted base58 {input:?}"
        );
    }
}

#[test]
fn checked_suffix_accepts_padded_maxima_and_rejects_overflow() {
    for (decode, zero, max, overflow) in [
        (
            SnowflakeId::from_base32 as fn(&str) -> _,
            "y",
            "x999999999999",
            "oyyyyyyyyyyyy",
        ),
        (
            SnowflakeId::from_base36,
            "0",
            "3w5e11264sgsf",
            "3w5e11264sgsg",
        ),
        (SnowflakeId::from_base58, "1", "JPwcyDCgEup", "JPwcyDCgEuq"),
    ] {
        let padding = zero.repeat(1024);
        assert_eq!(decode(&format!("{padding}{max}")).unwrap(), u64::MAX);
        assert!(decode(&format!("{padding}{overflow}")).is_err());
        assert!(decode(&format!("{padding}🙂")).is_err());
    }
}

#[test]
fn positional_decoders_preserve_leading_zero_compatibility() {
    assert_eq!(SnowflakeId::from_base32("yyyy").unwrap().as_u64(), 0);
    assert_eq!(SnowflakeId::from_base58("1111").unwrap().as_u64(), 0);
    assert_eq!(SnowflakeId::from_base32("yyyby").unwrap().as_u64(), 32);
    assert_eq!(SnowflakeId::from_base36("00010").unwrap().as_u64(), 36);
    assert_eq!(SnowflakeId::from_base58("11121").unwrap().as_u64(), 58);
    assert_eq!(
        SnowflakeId::from_base32("yyyyx999999999999")
            .unwrap()
            .as_u64(),
        u64::MAX
    );
    assert_eq!(
        SnowflakeId::from_base58("111JPwcyDCgEup").unwrap().as_u64(),
        u64::MAX
    );
}

#[test]
fn base64_decoder_requires_exactly_eight_bytes_with_canonical_padding() {
    for input in [
        "",               // empty input
        "AAAA",           // three bytes
        "AAAAAAAAAA==",   // seven bytes
        "AAAAAAAAAAAA",   // nine bytes
        "AAAAAAAAAAA",    // missing padding
        "AAAAAAAAAAA==",  // extra padding
        "AAAAAAAAAAA=\n", // trailing whitespace
        "AAAAAAAAAAB=",   // nonzero padding bits
        "__________8=",   // URL-safe alphabet
        "AAAAAAAAAA@=",   // invalid character
        "AAAAAAAA=AA=",   // interior padding
    ] {
        assert!(
            SnowflakeId::from_base64(input).is_err(),
            "unexpectedly accepted base64 {input:?}"
        );
    }
    assert!(SnowflakeId::from_base64(&"A".repeat(16_384)).is_err());
}

proptest! {
    #[test]
    fn encodings_roundtrip_entire_u64_range(raw in any::<u64>()) {
        let id = SnowflakeId::new(raw);
        prop_assert_eq!(format!("{id:+023}"), format!("{raw:+023}"));
        #[cfg(feature = "serde")]
        prop_assert_eq!(format!("{:>22}", snowflake_me::SnowflakeIdString(id)), format!("{raw:>22}"));
        prop_assert_eq!(id.hex(), format!("{raw:x}"));
        prop_assert_eq!(id.base2(), format!("{raw:b}"));
        prop_assert_eq!(id.string().parse::<SnowflakeId>().unwrap(), id);
        prop_assert_eq!(format!("0x{raw:x}").parse::<SnowflakeId>().unwrap(), id);
        prop_assert_eq!(SnowflakeId::from_base32(&id.base32()).unwrap(), id);
        prop_assert_eq!(SnowflakeId::from_base58(&id.base58()).unwrap(), id);
        prop_assert_eq!(SnowflakeId::from_base64(&id.base64()).unwrap(), id);
        prop_assert_eq!(u64::from_str_radix(&id.base36(), 36).unwrap(), raw);
        prop_assert_eq!(SnowflakeId::from_base36(&id.base36()).unwrap(), id);
    }
}

#[cfg(feature = "serde")]
mod serde_tests {
    use serde::Deserialize;
    use serde::de::value::{BorrowedStrDeserializer, BytesDeserializer, Error, StringDeserializer};
    use snowflake_me::{SnowflakeId, SnowflakeIdString};

    #[test]
    fn string_wrapper_preserves_decimal_hex_and_escaped_json_inputs() {
        let expected = SnowflakeIdString(SnowflakeId::new(123));
        for json in [
            r#""123""#,
            r#""0x7b""#,
            r#""0X7B""#,
            r#""\u0031\u0032\u0033""#,
        ] {
            assert_eq!(
                serde_json::from_str::<SnowflakeIdString>(json).unwrap(),
                expected
            );
            assert_eq!(
                serde_json::from_reader::<_, SnowflakeIdString>(json.as_bytes()).unwrap(),
                expected
            );
        }
        for raw in [0, (1 << 53) + 1, u64::MAX] {
            let id = SnowflakeIdString(SnowflakeId::new(raw));
            assert_eq!(id.to_string(), raw.to_string());
            let json = serde_json::to_string(&id).unwrap();
            assert_eq!(json, format!("\"{raw}\""));
            assert_eq!(
                serde_json::from_str::<SnowflakeIdString>(&json).unwrap(),
                id
            );
        }
    }

    #[test]
    fn string_wrapper_accepts_borrowed_owned_and_utf8_byte_visitors() {
        let expected = SnowflakeIdString(SnowflakeId::new(123));
        let borrowed = BorrowedStrDeserializer::<Error>::new("123");
        assert_eq!(SnowflakeIdString::deserialize(borrowed).unwrap(), expected);
        let owned = StringDeserializer::<Error>::new("123".to_string());
        assert_eq!(SnowflakeIdString::deserialize(owned).unwrap(), expected);
        let bytes = BytesDeserializer::<Error>::new(b"123");
        assert_eq!(SnowflakeIdString::deserialize(bytes).unwrap(), expected);
        let invalid = BytesDeserializer::<Error>::new(b"\xff");
        assert!(SnowflakeIdString::deserialize(invalid).is_err());
    }

    #[test]
    fn string_wrapper_rejects_non_strings_negative_and_overflowing_values() {
        for json in [
            "123",
            "null",
            "true",
            r#""""#,
            r#""-1""#,
            r#""18446744073709551616""#,
        ] {
            assert!(
                serde_json::from_str::<SnowflakeIdString>(json).is_err(),
                "{json}"
            );
        }
    }
}
