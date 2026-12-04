//! Port of `json.ts` (`jsonText` = `JSON.stringify`), plus the JavaScript number and string
//! formatting it implies, so every body the bot sends is byte for byte the Node bot's.
//!
//! Differences from `serde_json::to_string`: a whole float is written without ".0" (`3`, not
//! `3.0`), and large or tiny floats use JavaScript's exponent form (`1e+21`, `1e-7`). Object keys
//! keep the order the value has (serde_json's map order).

use serde_json::Value;

/// `JSON.stringify(value)`.
#[must_use]
pub fn json_text(value: &Value) -> String {
    let mut out = String::new();
    write_value(value, &mut out, false);
    out
}

/// `JSON.stringify` with every object's keys sorted (in JavaScript's UTF-16 order).
#[must_use]
pub fn json_text_sorted(value: &Value) -> String {
    let mut out = String::new();
    write_value(value, &mut out, true);
    out
}

fn write_value(value: &Value, out: &mut String, sorted: bool) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&number_text(n)),
        Value::String(s) => write_string(s, out),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_value(item, out, sorted);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            if sorted {
                entries.sort_by(|a, b| js_cmp(a.0, b.0));
            }
            for (i, (k, v)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_string(k, out);
                out.push(':');
                write_value(v, out, sorted);
            }
            out.push('}');
        }
    }
}

/// JavaScript's string order (UTF-16 code units), as `Array.prototype.sort` and `<` compare.
#[must_use]
pub fn js_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

fn number_text(n: &serde_json::Number) -> String {
    if let Some(i) = n.as_i64() {
        return i.to_string();
    }
    if let Some(u) = n.as_u64() {
        return js_number_text(u as f64);
    }
    js_number_text(n.as_f64().unwrap_or(f64::NAN))
}

/// `String(x)` for a finite number (JSON.stringify writes NaN and ±Infinity as `null`).
#[must_use]
pub fn js_number_text(x: f64) -> String {
    if !x.is_finite() {
        return "null".into();
    }
    if x == 0.0 {
        return "0".into();
    }
    let abs = x.abs();
    if (1e-7..1e21).contains(&abs) {
        if x.fract() == 0.0 && abs < 9.007_199_254_740_992e15 {
            return format!("{}", x as i64);
        }
        // Rust's shortest round-trip digits, without an exponent in this range (as JavaScript)
        let text = format!("{x}");
        if abs >= 1e-6 {
            return text;
        }
    }
    // the exponent form: Rust writes "1e21" and "1.5e-7"; JavaScript "1e+21" and "1.5e-7"
    let text = format!("{x:e}");
    match text.split_once('e') {
        Some((mantissa, exp)) if !exp.starts_with('-') => format!("{mantissa}e+{exp}"),
        _ => text,
    }
}

/// A string as `JSON.stringify` quotes it.
pub fn write_string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numbers_as_javascript_writes_them() {
        assert_eq!(js_number_text(3.0), "3");
        assert_eq!(js_number_text(2.5), "2.5");
        assert_eq!(js_number_text(1e21), "1e+21");
        assert_eq!(js_number_text(1.5e-7), "1.5e-7");
        assert_eq!(js_number_text(0.000_001), "0.000001");
        assert_eq!(js_number_text(-0.0), "0");
        assert_eq!(js_number_text(0.1 + 0.2), "0.30000000000000004");
    }

    #[test]
    fn stringify_keeps_order_and_escapes_like_javascript() {
        let v = json!({ "b": [1, 2.0, "x\n\u{1}"], "a": null });
        assert_eq!(json_text_sorted(&v), r#"{"a":null,"b":[1,2,"x\n\u0001"]}"#);
    }
}
