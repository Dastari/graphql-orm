//! RFC 8785 JSON Canonicalization Scheme (JCS).
//!
//! [`rfc8785_canonical_json`] is an opt-in encoder. The fingerprints and
//! bindings that existed before catalogue 0.11.0 do not use it and keep their
//! bytes: [`crate::canonical_json_hash`], the semantic catalogue and the
//! client metadata still hash compact `serde_json` output with keys sorted by
//! UTF-8 bytes. New formats name this encoding in their algorithm identifier.
//!
//! RFC 8785 and the earlier encoding give the same bytes unless a value holds
//! a number with a fraction or exponent, an integer above 2^53 in magnitude,
//! or two keys of one object that sort differently by UTF-16 code unit than
//! by UTF-8 byte (a key above U+FFFF beside a key in U+E000..=U+FFFF).
//!
//! The encoder is exact for the double it is given. Reading JSON text into a
//! [`Value`] is the caller's step: without its `float_roundtrip` feature,
//! `serde_json` may read a long decimal as a neighbouring double.

use std::fmt::Write as _;
use std::io;

use serde_json::Value;

use crate::canonical::Sha256Writer;

/// Largest exact safe integer magnitude representable in IEEE 754 binary64 (`2^53`).
const MAX_SAFE_INTEGER: i64 = 1_i64 << 53;
const MAX_SAFE_INTEGER_F64: f64 = 9_007_199_254_740_992.0;

/// A value RFC 8785 cannot encode.
///
/// RFC 8785 numbers are IEEE 754 doubles. An integer that is not exactly a
/// double, for example `9007199254740993`, is refused, because encoding it
/// would silently change the value. With `serde_json/arbitrary_precision`
/// this includes integers of any length, and a number too large to be a
/// finite double is refused as well.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Rfc8785Error {
    message: &'static str,
}

impl Rfc8785Error {
    /// Returns the stable diagnostic.
    pub const fn message(&self) -> &'static str {
        self.message
    }
}

impl std::fmt::Display for Rfc8785Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message)
    }
}

impl std::error::Error for Rfc8785Error {}

/// Encodes `value` as RFC 8785 canonical JSON.
///
/// Object members are ordered by the UTF-16 code units of their names,
/// numbers use the ECMAScript `Number::toString` form, strings use the
/// `JSON.stringify` escapes, and no whitespace is written. Array order is
/// kept.
///
/// # What the caller must check first
///
/// The encoder sees a [`Value`], not JSON text, and two things RFC 8785
/// forbids are already gone by then:
///
/// - **Duplicate member names.** A `Value` object holds one value per name.
///   When `serde_json` reads text with a repeated name it keeps the last
///   value and reports nothing. A caller that canonicalizes untrusted text
///   must reject repeated names while parsing, at every depth.
/// - **Non-finite numbers.** JSON has no NaN or infinity, and `serde_json`
///   turns a non-finite float into `null` when it builds a `Value`. A caller
///   that builds values from floats must refuse non-finite ones itself.
///
/// Reading a decimal into a double is also the caller's step; see the module
/// documentation.
///
/// # Errors
///
/// Returns an error for an integer that is not exactly an IEEE 754 double or
/// for a number that is not a finite double.
pub fn rfc8785_canonical_json(value: &Value) -> Result<Vec<u8>, Rfc8785Error> {
    let mut output = Vec::new();
    write_value(value, &mut output)?;
    Ok(output)
}

/// Returns the lowercase hexadecimal SHA-256 of [`rfc8785_canonical_json`].
///
/// # Errors
///
/// Returns an error when the value has no RFC 8785 encoding.
pub fn rfc8785_json_hash(value: &Value) -> Result<String, Rfc8785Error> {
    let mut writer = Sha256Writer::new();
    write_value(value, &mut writer)?;
    Ok(writer.finish_hex())
}

fn write_bytes<W: io::Write>(output: &mut W, bytes: &[u8]) {
    output
        .write_all(bytes)
        .expect("in-memory RFC 8785 writer cannot fail");
}

enum Container<'a> {
    Array {
        items: std::slice::Iter<'a, Value>,
        first: bool,
    },
    Object {
        members: std::vec::IntoIter<(&'a str, &'a Value)>,
        first: bool,
    },
}

fn write_value<W: io::Write>(value: &Value, output: &mut W) -> Result<(), Rfc8785Error> {
    write_value_tracked(value, output, None)
}

fn write_value_tracked<W: io::Write>(
    root: &Value,
    output: &mut W,
    mut max_stack_len: Option<&mut usize>,
) -> Result<(), Rfc8785Error> {
    let mut stack: Vec<Container<'_>> = Vec::with_capacity(16);
    let mut current: Option<&Value> = Some(root);

    loop {
        if let Some(value) = current.take() {
            match value {
                Value::Null => write_bytes(output, b"null"),
                Value::Bool(true) => write_bytes(output, b"true"),
                Value::Bool(false) => write_bytes(output, b"false"),
                Value::Number(number) => write_number(number, output)?,
                Value::String(string) => write_string(string, output),
                Value::Array(values) => {
                    write_bytes(output, b"[");
                    stack.push(Container::Array {
                        items: values.iter(),
                        first: true,
                    });
                    if let Some(max_len) = max_stack_len.as_deref_mut() {
                        *max_len = (*max_len).max(stack.len());
                    }
                }
                Value::Object(members) => {
                    let mut sorted: Vec<(&str, &Value)> = members
                        .iter()
                        .map(|(name, val)| (name.as_str(), val))
                        .collect();
                    sorted.sort_by(|(left, _), (right, _)| {
                        left.encode_utf16().cmp(right.encode_utf16())
                    });
                    write_bytes(output, b"{");
                    stack.push(Container::Object {
                        members: sorted.into_iter(),
                        first: true,
                    });
                    if let Some(max_len) = max_stack_len.as_deref_mut() {
                        *max_len = (*max_len).max(stack.len());
                    }
                }
            }
            continue;
        }

        match stack.last_mut() {
            None => return Ok(()),
            Some(Container::Array { items, first }) => {
                if let Some(next_item) = items.next() {
                    if *first {
                        *first = false;
                    } else {
                        write_bytes(output, b",");
                    }
                    current = Some(next_item);
                } else {
                    write_bytes(output, b"]");
                    stack.pop();
                }
            }
            Some(Container::Object { members, first }) => {
                if let Some((name, next_val)) = members.next() {
                    if *first {
                        *first = false;
                    } else {
                        write_bytes(output, b",");
                    }
                    write_string(name, output);
                    write_bytes(output, b":");
                    current = Some(next_val);
                } else {
                    write_bytes(output, b"}");
                    stack.pop();
                }
            }
        }
    }
}

fn write_number<W: io::Write>(
    number: &serde_json::Number,
    output: &mut W,
) -> Result<(), Rfc8785Error> {
    // Fast path for exact safe integers (|n| <= 2^53): every such integer is
    // an exact IEEE 754 binary64 whose ECMAScript Number::toString form is its
    // base-10 integer spelling (with -0 normalized to 0).
    if let Some(value) = number.as_i64()
        && (-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&value)
    {
        write!(output, "{value}").expect("in-memory RFC 8785 writer cannot fail");
        return Ok(());
    }
    // With `serde_json/arbitrary_precision` a number keeps the text it was
    // written with, and `to_string` returns it; without, it returns the
    // integer or double that was stored. Both are read the same way.
    let mut encoded = String::new();
    write_double(
        number_double(&number.to_string(), number.as_f64())?,
        &mut encoded,
    );
    write_bytes(output, encoded.as_bytes());
    Ok(())
}

/// The double a JSON number stands for, from its text and from the double
/// `serde_json` reads it as.
///
/// An integer written without fraction or exponent must be exactly a double,
/// whatever its length: `as_f64` would round `18446744073709551617` to a
/// neighbour, so the text is checked instead. Any other number is the double
/// it reads as, which must be finite.
fn number_double(lexeme: &str, read: Option<f64>) -> Result<f64, Rfc8785Error> {
    const INEXACT: Rfc8785Error = Rfc8785Error {
        message: "integer is not exactly representable as an RFC 8785 number",
    };
    let digits = lexeme.strip_prefix('-').unwrap_or(lexeme);
    if digits.is_empty() || !digits.bytes().all(|digit| digit.is_ascii_digit()) {
        return read
            .filter(|double| double.is_finite())
            .ok_or(Rfc8785Error {
                message: "number is not a finite IEEE 754 double",
            });
    }
    let double = lexeme.parse::<f64>().map_err(|_| INEXACT)?;
    let significant = digits.trim_start_matches('0');
    let significant = if significant.is_empty() {
        "0"
    } else {
        significant
    };
    // With a precision, Rust writes the exact decimal value of a double.
    if !double.is_finite() || format!("{:.0}", double.abs()) != significant {
        return Err(INEXACT);
    }
    Ok(double)
}

/// ECMAScript `Number::toString` for a finite double.
fn write_double(value: f64, output: &mut String) {
    if value == 0.0 {
        output.push('0');
        return;
    }
    if value.fract() == 0.0 && value.abs() <= MAX_SAFE_INTEGER_F64 {
        write!(output, "{}", value as i64).expect("writing to String cannot fail");
        return;
    }
    if value < 0.0 {
        output.push('-');
    }
    let (digits, exponent) = shortest_digits(value.abs());
    let count = digits.len() as i32;
    // The value is 0.<digits> * 10^point.
    let point = exponent + 1;
    if count <= point && point <= 21 {
        output.push_str(&digits);
        output.extend(std::iter::repeat_n('0', (point - count) as usize));
    } else if 0 < point && point <= 21 {
        output.push_str(&digits[..point as usize]);
        output.push('.');
        output.push_str(&digits[point as usize..]);
    } else if -6 < point && point <= 0 {
        output.push_str("0.");
        output.extend(std::iter::repeat_n('0', (-point) as usize));
        output.push_str(&digits);
    } else {
        output.push_str(&digits[..1]);
        if count > 1 {
            output.push('.');
            output.push_str(&digits[1..]);
        }
        output.push('e');
        output.push(if point > 0 { '+' } else { '-' });
        output.push_str(&(point - 1).abs().to_string());
    }
}

/// Splits Rust's exponent form into its digits and decimal exponent.
fn scientific_parts(scientific: &str) -> (String, i32) {
    let (mantissa, exponent) = scientific
        .split_once('e')
        .expect("exponent form always contains an exponent");
    (
        mantissa.replace('.', ""),
        exponent
            .parse()
            .expect("exponent form always has an integer exponent"),
    )
}

/// The shortest decimal digits that read back as `value`, and the decimal
/// exponent of the first digit, as ECMAScript chooses them.
///
/// Rust's exponent form without a precision gives the shortest digits and,
/// among those, the closest to the value. ECMAScript adds one rule: when two
/// shortest candidates are equally close, the one with the even last digit
/// wins. `1424953923781206.25` is such a value: Rust writes `…206.3` and
/// ECMAScript `…206.2`.
fn shortest_digits(value: f64) -> (String, i32) {
    let (digits, exponent) = scientific_parts(&format!("{value:e}"));
    // A double has at most 767 significant decimal digits, so this is exact.
    let (exact, exact_exponent) = scientific_parts(&format!("{value:.766e}"));
    let count = digits.len();
    let tie = exact_exponent == exponent
        && exact.as_bytes()[count] == b'5'
        && exact.as_bytes()[count + 1..]
            .iter()
            .all(|digit| *digit == b'0');
    if !tie {
        return (digits, exponent);
    }
    let truncated = &exact[..count];
    let last = truncated.as_bytes()[count - 1];
    let even = if (last - b'0').is_multiple_of(2) {
        truncated.to_owned()
    } else if last == b'9' {
        // The next candidate would end in zero, so it is not a shortest one.
        return (digits, exponent);
    } else {
        format!("{}{}", &truncated[..count - 1], (last + 1) as char)
    };
    let reads_back = format!("{even}e{}", exponent - (count as i32 - 1))
        .parse::<f64>()
        .is_ok_and(|parsed| parsed == value);
    if reads_back {
        (even, exponent)
    } else {
        (digits, exponent)
    }
}

fn write_string<W: io::Write>(value: &str, output: &mut W) {
    write_bytes(output, b"\"");
    let mut chunk_start = 0;
    for (index, character) in value.char_indices() {
        let escaped = match character {
            '"' => Some("\\\""),
            '\\' => Some("\\\\"),
            '\u{8}' => Some("\\b"),
            '\u{c}' => Some("\\f"),
            '\n' => Some("\\n"),
            '\r' => Some("\\r"),
            '\t' => Some("\\t"),
            _ => None,
        };
        if let Some(replacement) = escaped {
            if chunk_start < index {
                write_bytes(output, &value.as_bytes()[chunk_start..index]);
            }
            write_bytes(output, replacement.as_bytes());
            chunk_start = index + character.len_utf8();
        } else if character < '\u{20}' {
            if chunk_start < index {
                write_bytes(output, &value.as_bytes()[chunk_start..index]);
            }
            write!(output, "\\u{:04x}", character as u32)
                .expect("in-memory RFC 8785 writer cannot fail");
            chunk_start = index + character.len_utf8();
        }
    }
    if chunk_start < value.len() {
        write_bytes(output, &value.as_bytes()[chunk_start..]);
    }
    write_bytes(output, b"\"");
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn encode(value: &Value) -> String {
        String::from_utf8(rfc8785_canonical_json(value).unwrap()).unwrap()
    }

    fn double(bits: u64) -> String {
        let mut output = String::new();
        write_double(f64::from_bits(bits), &mut output);
        output
    }

    /// The number samples of RFC 8785 appendix B.
    #[test]
    fn appendix_b_number_samples_match() {
        for (bits, expected) in [
            (0x0000_0000_0000_0000_u64, "0"),
            (0x8000_0000_0000_0000, "0"),
            (0x0000_0000_0000_0001, "5e-324"),
            (0x8000_0000_0000_0001, "-5e-324"),
            (0x7fef_ffff_ffff_ffff, "1.7976931348623157e+308"),
            (0xffef_ffff_ffff_ffff, "-1.7976931348623157e+308"),
            (0x4340_0000_0000_0000, "9007199254740992"),
            (0xc340_0000_0000_0000, "-9007199254740992"),
            (0x4430_0000_0000_0000, "295147905179352830000"),
            (0x44b5_2d02_c7e1_4af5, "9.999999999999997e+22"),
            (0x44b5_2d02_c7e1_4af6, "1e+23"),
            (0x44b5_2d02_c7e1_4af7, "1.0000000000000001e+23"),
            (0x444b_1ae4_d6e2_ef4e, "999999999999999700000"),
            (0x444b_1ae4_d6e2_ef4f, "999999999999999900000"),
            (0x444b_1ae4_d6e2_ef50, "1e+21"),
            (0x3eb0_c6f7_a0b5_ed8c, "9.999999999999997e-7"),
            (0x3eb0_c6f7_a0b5_ed8d, "0.000001"),
            (0x41b3_de43_5555_5553, "333333333.3333332"),
            (0x41b3_de43_5555_5554, "333333333.33333325"),
            (0x41b3_de43_5555_5555, "333333333.3333333"),
            (0x41b3_de43_5555_5556, "333333333.3333334"),
            (0x41b3_de43_5555_5557, "333333333.33333343"),
            (0xbecb_f647_612f_3696, "-0.0000033333333333333333"),
            (0x4314_3ff3_c1cb_0959, "1424953923781206.2"),
        ] {
            assert_eq!(double(bits), expected, "{bits:#018x}");
        }
    }

    /// The object of RFC 8785 section 3.2.3, whose member order differs
    /// between UTF-16 code units and UTF-8 bytes.
    #[test]
    fn members_sort_by_utf16_code_units() {
        let value = json!({
            "\u{20ac}": "Euro Sign",
            "\r": "Carriage Return",
            "\u{fb33}": "Hebrew Letter Dalet With Dagesh",
            "1": "One",
            "\u{1f600}": "Emoji: Grinning Face",
            "\u{80}": "Control",
            "\u{f6}": "Latin Small Letter O With Diaeresis",
        });
        let encoded = encode(&value);
        let order = [
            "Carriage Return",
            "One",
            "Control",
            "Latin Small Letter O With Diaeresis",
            "Euro Sign",
            "Emoji: Grinning Face",
            "Hebrew Letter Dalet With Dagesh",
        ];
        let positions = order
            .iter()
            .map(|label| encoded.find(label).expect("label is encoded"))
            .collect::<Vec<_>>();
        assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
        // UTF-8 byte order would put the emoji last.
        assert!(encoded.starts_with("{\"\\r\":"));
    }

    /// The whole sample of RFC 8785 section 3.2.2 and 3.2.4.
    #[test]
    fn section_3_sample_encodes_to_the_published_bytes() {
        let mut value: Value = serde_json::from_str(
            r#"{
                "numbers": [0, 1E30, 4.50, 2e-3, 0.000000000000000000000000001],
                "string": "\u20ac$\u000F\u000aA'\u0042\u0022\u005c\\\"\/",
                "literals": [null, true, false]
            }"#,
        )
        .unwrap();
        // `serde_json` reads the sample's `333333333.33333329` as a
        // neighbouring double unless its `float_roundtrip` feature is on, so
        // the correctly rounded double is supplied here.
        value["numbers"][0] = json!("333333333.33333329".parse::<f64>().unwrap());
        assert_eq!(
            encode(&value),
            "{\"literals\":[null,true,false],\"numbers\":[333333333.3333333,1e+30,4.5,0.002,1e-27],\
             \"string\":\"\u{20ac}$\\u000f\\nA'B\\\"\\\\\\\\\\\"/\"}"
        );
    }

    #[test]
    fn integers_keep_their_digits_and_inexact_integers_are_refused() {
        assert_eq!(
            encode(&json!([0, -1, 9007199254740992_u64])),
            "[0,-1,9007199254740992]"
        );
        // Exactly a double, so encoded as ECMAScript prints that double.
        assert_eq!(encode(&json!(1_u64 << 60)), "1152921504606847000");
        for inexact in [
            json!(9007199254740993_u64),
            json!(u64::MAX),
            json!(i64::MIN + 1),
            json!({"nested": [9007199254740993_i64]}),
        ] {
            assert!(rfc8785_canonical_json(&inexact).is_err(), "{inexact}");
        }
        assert_eq!(encode(&json!(i64::MIN)), "-9223372036854776000");
    }

    /// The text of a number decides, so the result is the same whether or
    /// not `serde_json/arbitrary_precision` keeps that text.
    #[test]
    fn integer_lexemes_must_be_exactly_a_double_at_any_length() {
        let encoded = |lexeme: &str, read| {
            number_double(lexeme, read).map(|double| {
                let mut output = String::new();
                write_double(double, &mut output);
                output
            })
        };
        for (lexeme, expected) in [
            ("0", "0"),
            ("-0", "0"),
            ("7", "7"),
            ("-9007199254740992", "-9007199254740992"),
            // 2^64 and 2^128 are doubles, although neither fits `u64`.
            ("18446744073709551616", "18446744073709552000"),
            (
                "340282366920938463463374607431768211456",
                "3.402823669209385e+38",
            ),
        ] {
            // `as_f64` is not consulted for an integer, so a wrong reading
            // of it changes nothing.
            assert_eq!(encoded(lexeme, Some(1.5)).unwrap(), expected, "{lexeme}");
            assert_eq!(encoded(lexeme, None).unwrap(), expected, "{lexeme}");
        }
        let too_long = "9".repeat(400);
        for inexact in [
            "9007199254740993",
            "18446744073709551615",
            "18446744073709551617",
            "-18446744073709551617",
            "340282366920938463463374607431768211457",
            too_long.as_str(),
        ] {
            // `as_f64` would have rounded each of these to a neighbour.
            let rounded = inexact.parse::<f64>().ok();
            assert!(encoded(inexact, rounded).is_err(), "{inexact}");
        }
        // Not an integer lexeme: the double it reads as, when finite.
        assert_eq!(encoded("1.0", Some(1.0)).unwrap(), "1");
        assert_eq!(encoded("1e2", Some(100.0)).unwrap(), "100");
        assert_eq!(encoded("-2.5E-3", Some(-0.0025)).unwrap(), "-0.0025");
        assert!(encoded("1e400", Some(f64::INFINITY)).is_err());
        assert!(encoded("1e400", None).is_err());
        assert!(encoded("-", None).is_err());
    }

    /// What is lost before a `Value` exists, which the encoder cannot see.
    #[test]
    fn duplicate_names_and_non_finite_numbers_are_gone_before_encoding() {
        let parsed: Value = serde_json::from_str(r#"{"a":1,"a":2}"#).unwrap();
        assert_eq!(encode(&parsed), r#"{"a":2}"#);
        assert_eq!(encode(&json!(f64::NAN)), "null");
        assert_eq!(
            encode(&json!([f64::INFINITY, f64::NEG_INFINITY])),
            "[null,null]"
        );
    }

    /// Where the earlier sorted `serde_json` encoding and RFC 8785 disagree.
    #[test]
    fn differences_from_the_earlier_encoding_are_exactly_the_documented_ones() {
        let earlier = |value: &Value| {
            String::from_utf8(crate::semantic::canonical_json_bytes(value)).unwrap()
        };
        for same in [
            json!({"b": [1, 2, {"a": null}], "a": "text\n\u{1}\"", "c": true}),
            json!({"limit": 4294967295_u32, "name": "caf\u{e9}"}),
            json!([]),
            json!({}),
        ] {
            assert_eq!(encode(&same), earlier(&same));
        }
        for (different, expected) in [
            (json!(1.0), "1"),
            (json!(1e21), "1e+21"),
            (json!(-0.0), "0"),
            (json!(1.5e-7), "1.5e-7"),
        ] {
            assert_eq!(encode(&different), expected);
        }
        assert_ne!(encode(&json!(1.0)), earlier(&json!(1.0)));
    }

    /// Every encoded double reads back as the same double, in at most 17
    /// significant digits.
    #[test]
    fn encoded_doubles_read_back_exactly() {
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut checked = 0;
        while checked < 20_000 {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let value = f64::from_bits(state ^ (state >> 29));
            if !value.is_finite() {
                continue;
            }
            let mut encoded = String::new();
            write_double(value, &mut encoded);
            assert_eq!(encoded.parse::<f64>().unwrap(), value, "{encoded}");
            let digits = encoded
                .split('e')
                .next()
                .unwrap()
                .chars()
                .filter(char::is_ascii_digit)
                .collect::<String>();
            let significant = digits.trim_matches('0').len();
            assert!(significant <= 17, "{encoded}");
            checked += 1;
        }
    }

    /// Two shortest candidates at the same distance: the even one is chosen.
    #[test]
    fn ties_between_shortest_candidates_choose_the_even_digit() {
        for (value, expected) in [
            (1_424_953_923_781_206.0_f64 + 0.25, "1424953923781206.2"),
            (1_424_953_923_781_206.0 + 0.75, "1424953923781206.8"),
            (-1_424_953_923_781_206.0 - 0.25, "-1424953923781206.2"),
            // Exactly representable in fewer digits: no tie to break.
            (0.5, "0.5"),
            (2.5, "2.5"),
            (2_251_799_813_685_248.0 + 0.5, "2251799813685248.5"),
        ] {
            let mut encoded = String::new();
            write_double(value, &mut encoded);
            assert_eq!(encoded, expected);
            assert_eq!(encoded.parse::<f64>().unwrap(), value);
        }
    }

    #[test]
    fn hash_is_the_sha256_of_the_canonical_bytes() {
        assert_eq!(
            rfc8785_json_hash(&json!({})).unwrap(),
            "44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a"
        );
        assert_eq!(
            rfc8785_json_hash(&json!({"b": 2, "a": 1})).unwrap(),
            rfc8785_json_hash(&json!({"a": 1, "b": 2})).unwrap()
        );
        assert_ne!(
            rfc8785_json_hash(&json!({"x": [1, 2]})).unwrap(),
            rfc8785_json_hash(&json!({"x": [2, 1]})).unwrap()
        );
    }

    #[test]
    fn deeply_nested_values_encode_and_hash_iteratively() {
        for depth in [129_usize, 10_000_usize] {
            let mut nested = Value::Null;
            for _ in 0..depth {
                nested = Value::Array(vec![nested]);
            }
            let expected = format!("{}null{}", "[".repeat(depth), "]".repeat(depth));
            let mut tracked_bytes = Vec::new();
            let mut max_stack_len = 0;
            write_value_tracked(&nested, &mut tracked_bytes, Some(&mut max_stack_len)).unwrap();
            assert_eq!(max_stack_len, depth);
            assert!(max_stack_len <= depth + 1);
            assert_eq!(tracked_bytes, expected.as_bytes());
            assert_eq!(
                rfc8785_canonical_json(&nested).unwrap(),
                expected.as_bytes()
            );
            assert_eq!(
                rfc8785_json_hash(&nested).unwrap(),
                crate::canonical::hex_sha256(expected.as_bytes())
            );
            // Tear down iteratively so serde_json::Value's recursive Drop does not overflow.
            while let Value::Array(mut items) = nested {
                if let Some(inner) = items.pop() {
                    nested = inner;
                } else {
                    break;
                }
            }
        }
    }

    #[test]
    fn wide_array_and_wide_object_keep_stack_bounded_by_depth() {
        const WIDE_LEN: usize = 1_000_000;
        let wide_array = Value::Array(vec![Value::from(0); WIDE_LEN]);
        let mut expected = Vec::with_capacity(WIDE_LEN * 2 + 1);
        expected.push(b'[');
        for index in 0..WIDE_LEN {
            if index > 0 {
                expected.push(b',');
            }
            expected.push(b'0');
        }
        expected.push(b']');
        let expected_hash = crate::canonical::hex_sha256(&expected);

        let mut tracked_bytes = Vec::with_capacity(expected.len());
        let mut max_stack_len = 0;
        write_value_tracked(&wide_array, &mut tracked_bytes, Some(&mut max_stack_len)).unwrap();
        assert_eq!(max_stack_len, 1);
        assert_eq!(tracked_bytes, expected);
        assert_eq!(rfc8785_canonical_json(&wide_array).unwrap(), expected);
        assert_eq!(rfc8785_json_hash(&wide_array).unwrap(), expected_hash);

        let mut wide_map = serde_json::Map::new();
        for index in 0..1_000_usize {
            wide_map.insert(format!("k{index:04}"), Value::from(index));
        }
        let wide_object = Value::Object(wide_map);
        let mut obj_bytes = Vec::new();
        let mut obj_max_stack = 0;
        write_value_tracked(&wide_object, &mut obj_bytes, Some(&mut obj_max_stack)).unwrap();
        assert_eq!(obj_max_stack, 1);
        assert_eq!(
            rfc8785_json_hash(&wide_object).unwrap(),
            crate::canonical::hex_sha256(&obj_bytes)
        );
    }

    #[test]
    fn integer_fast_path_matches_rfc8785_exact_boundaries() {
        for (value, expected) in [
            (json!(0), "0"),
            (json!(-0), "0"),
            (json!(0.0), "0"),
            (json!(-0.0), "0"),
            (json!(1), "1"),
            (json!(1.0), "1"),
            (json!(-42), "-42"),
            (json!(-42.0), "-42"),
            (json!(MAX_SAFE_INTEGER), "9007199254740992"),
            (json!(-MAX_SAFE_INTEGER), "-9007199254740992"),
        ] {
            assert_eq!(encode(&value), expected);
            assert_eq!(
                rfc8785_json_hash(&value).unwrap(),
                crate::canonical::hex_sha256(expected.as_bytes())
            );
        }
    }
}
