use std::time::{Duration, Instant};

use fend_core::Interrupt;

use crate::modules::{
    LauncherModule, ModuleAction, ModuleDescriptor, ModuleResult, ModuleResultKind,
};

const EVAL_TIMEOUT: Duration = Duration::from_millis(20);
const MAX_QUERY_LEN: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalcResult {
    pub expression: String,
    pub display: String,
    pub copy_value: String,
}

struct TimeoutInterrupt {
    deadline: Instant,
}

impl TimeoutInterrupt {
    fn new(timeout: Duration) -> Self {
        Self {
            deadline: Instant::now() + timeout,
        }
    }
}

impl Interrupt for TimeoutInterrupt {
    fn should_interrupt(&self) -> bool {
        Instant::now() >= self.deadline
    }
}

/// Pluggable Inline Calculator module (stateless; zero background threads or RAM overhead).
#[derive(Default)]
pub struct CalculatorModule;

impl CalculatorModule {
    pub const DESCRIPTOR: ModuleDescriptor = ModuleDescriptor {
        id: "calculator",
        name: "Inline Calculator & Converter",
        description: "Evaluate math, unit conversions (temp, length, weight, data), and timezones offline.",
        slash_command: Some("calc"),
        default_enabled: true,
        immediate_slash: false,
        constructor: Self::build,
    };

    pub fn new() -> Self {
        Self
    }

    fn build() -> Box<dyn LauncherModule> {
        Box::new(Self::new())
    }
}

impl LauncherModule for CalculatorModule {
    fn query(&self, input: &str, is_slash_mode: bool) -> Vec<ModuleResult> {
        let eval_res = if is_slash_mode {
            evaluate_explicit(input)
        } else {
            evaluate(input)
        };

        let Some(calc) = eval_res else {
            return Vec::new();
        };

        vec![ModuleResult {
            module_id: Self::DESCRIPTOR.id,
            action_id: calc.copy_value,
            title: calc.display,
            subtitle: "Press Enter to copy result".to_string(),
            badge: "Calculator".to_string(),
            kind: ModuleResultKind::Calculator {
                expression: calc.expression,
            },
            preview: None,
            score: 100_000,
        }]
    }

    fn execute(&mut self, action_id: &str) -> ModuleAction {
        if action_id.is_empty() {
            ModuleAction::None
        } else {
            ModuleAction::CopyAndHide(action_id.to_string())
        }
    }
}

/// Evaluates a passive search query when it clearly signals calculation or unit/timezone conversion intent.
pub fn evaluate(query: &str) -> Option<CalcResult> {
    let trimmed = query.trim();
    if let Some(conv) = try_smart_convert(trimmed) {
        return Some(conv);
    }
    if !looks_like_math_expression(trimmed) {
        return None;
    }
    evaluate_with_fend(trimmed, true)
}

/// Evaluates an explicit `/calc <expr>` query with relaxed filtering (allowing e.g. `/calc pi`).
pub fn evaluate_explicit(query: &str) -> Option<CalcResult> {
    let trimmed = query.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_QUERY_LEN {
        return None;
    }
    if let Some(conv) = try_smart_convert(trimmed) {
        return Some(conv);
    }
    evaluate_with_fend(trimmed, false)
}

// ============================================================================
// Offline Smart Converter (Temperature, Length, Weight, Data Storage, Timezones)
// ============================================================================

fn try_smart_convert(input: &str) -> Option<CalcResult> {
    if input.len() < 4 || input.len() > MAX_QUERY_LEN {
        return None;
    }
    let (lhs_raw, rhs_raw) = split_conversion_connector(input)?;
    let lhs = lhs_raw.trim();
    let rhs = rhs_raw.trim();
    if lhs.is_empty() || rhs.is_empty() {
        return None;
    }

    if let Some(tz_res) = try_convert_timezone(lhs, rhs, input) {
        return Some(tz_res);
    }

    let (value, from_unit) = parse_value_and_unit(lhs)?;
    let to_unit = rhs.trim_start_matches('°').trim().to_ascii_lowercase();
    if from_unit.is_empty() || to_unit.is_empty() {
        return None;
    }

    if let Some((converted, unit_label)) = convert_temperature(value, &from_unit, &to_unit) {
        let formatted = format!("{} {unit_label}", format_number(converted));
        return Some(CalcResult {
            expression: input.to_string(),
            display: formatted.clone(),
            copy_value: formatted,
        });
    }

    if let Some((converted, unit_label)) = convert_length(value, &from_unit, &to_unit) {
        let formatted = format!("{} {unit_label}", format_number(converted));
        return Some(CalcResult {
            expression: input.to_string(),
            display: formatted.clone(),
            copy_value: formatted,
        });
    }

    if let Some((converted, unit_label)) = convert_weight(value, &from_unit, &to_unit) {
        let formatted = format!("{} {unit_label}", format_number(converted));
        return Some(CalcResult {
            expression: input.to_string(),
            display: formatted.clone(),
            copy_value: formatted,
        });
    }

    if let Some((converted, unit_label)) = convert_data_storage(value, &from_unit, &to_unit) {
        let formatted = format!("{} {unit_label}", format_number(converted));
        return Some(CalcResult {
            expression: input.to_string(),
            display: formatted.clone(),
            copy_value: formatted,
        });
    }

    None
}

fn split_conversion_connector(input: &str) -> Option<(&str, &str)> {
    let lower = input.to_ascii_lowercase();
    for sep in [" to ", " in ", " as ", " -> "] {
        if let Some(pos) = lower.rfind(sep) {
            return Some((&input[..pos], &input[pos + sep.len()..]));
        }
    }
    None
}

fn parse_value_and_unit(lhs: &str) -> Option<(f64, String)> {
    let s = lhs.trim();
    let mut split_idx = 0usize;
    let bytes = s.as_bytes();
    if split_idx < bytes.len() && (bytes[split_idx] == b'+' || bytes[split_idx] == b'-') {
        split_idx += 1;
    }
    let mut dot_seen = false;
    let mut digit_seen = false;
    while split_idx < bytes.len() {
        let b = bytes[split_idx];
        if b.is_ascii_digit() || b == b'_' || b == b',' {
            if b.is_ascii_digit() {
                digit_seen = true;
            }
            split_idx += 1;
        } else if b == b'.' && !dot_seen {
            dot_seen = true;
            split_idx += 1;
        } else {
            break;
        }
    }
    if !digit_seen {
        return None;
    }

    let num_str: String = s[..split_idx]
        .chars()
        .filter(|&c| c != '_' && c != ',')
        .collect();
    let value: f64 = num_str.parse().ok()?;
    let unit = s[split_idx..]
        .trim()
        .trim_start_matches('°')
        .trim()
        .to_ascii_lowercase();
    (!unit.is_empty()).then_some((value, unit))
}

fn format_number(val: f64) -> String {
    let rounded = (val * 100.0).round() / 100.0;
    let normalized = if rounded.abs() < 1e-9 { 0.0 } else { rounded };
    if (normalized.fract()).abs() < 1e-9 {
        format!("{normalized:.0}")
    } else {
        let s = format!("{normalized:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn parse_temp_unit(u: &str) -> Option<(&'static str, &'static str)> {
    match u {
        "c" | "celsius" | "centigrade" => Some(("c", "°C")),
        "f" | "fahrenheit" => Some(("f", "°F")),
        "k" | "kelvin" => Some(("k", "K")),
        _ => None,
    }
}

fn convert_temperature(value: f64, from: &str, to: &str) -> Option<(f64, &'static str)> {
    let (fk, _) = parse_temp_unit(from)?;
    let (tk, label) = parse_temp_unit(to)?;
    if fk == tk {
        return None;
    }
    let celsius = match fk {
        "c" => value,
        "f" => (value - 32.0) * 5.0 / 9.0,
        "k" => value - 273.15,
        _ => return None,
    };
    let out = match tk {
        "c" => celsius,
        "f" => celsius * 9.0 / 5.0 + 32.0,
        "k" => celsius + 273.15,
        _ => return None,
    };
    Some((out, label))
}

fn length_to_meters(u: &str) -> Option<(f64, &'static str)> {
    match u {
        "mm" | "millimeter" | "millimeters" => Some((0.001, "mm")),
        "cm" | "centimeter" | "centimeters" => Some((0.01, "cm")),
        "m" | "meter" | "meters" => Some((1.0, "m")),
        "km" | "kilometer" | "kilometers" => Some((1000.0, "km")),
        "in" | "inch" | "inches" => Some((0.0254, "in")),
        "ft" | "foot" | "feet" => Some((0.3048, "ft")),
        "yd" | "yard" | "yards" => Some((0.9144, "yd")),
        "mi" | "mile" | "miles" => Some((1609.344, "mi")),
        _ => None,
    }
}

fn convert_length(value: f64, from: &str, to: &str) -> Option<(f64, &'static str)> {
    let (from_m, from_lbl) = length_to_meters(from)?;
    let (to_m, to_lbl) = length_to_meters(to)?;
    if from_lbl == to_lbl {
        return None;
    }
    Some((value * from_m / to_m, to_lbl))
}

fn weight_to_grams(u: &str) -> Option<(f64, &'static str)> {
    match u {
        "mg" | "milligram" | "milligrams" => Some((0.001, "mg")),
        "g" | "gram" | "grams" => Some((1.0, "g")),
        "kg" | "kilogram" | "kilograms" => Some((1000.0, "kg")),
        "oz" | "ounce" | "ounces" => Some((28.349_523_125, "oz")),
        "lb" | "lbs" | "pound" | "pounds" => Some((453.592_37, "lb")),
        "st" | "stone" | "stones" => Some((6_350.293_18, "st")),
        _ => None,
    }
}

fn convert_weight(value: f64, from: &str, to: &str) -> Option<(f64, &'static str)> {
    let (from_g, from_lbl) = weight_to_grams(from)?;
    let (to_g, to_lbl) = weight_to_grams(to)?;
    if from_lbl == to_lbl {
        return None;
    }
    Some((value * from_g / to_g, to_lbl))
}

fn data_to_bytes(u: &str) -> Option<(f64, &'static str)> {
    const KIB: f64 = 1024.0;
    match u {
        "b" | "byte" | "bytes" => Some((1.0, "B")),
        "kb" | "kib" => Some((KIB, "KB")),
        "mb" | "mib" => Some((KIB * KIB, "MB")),
        "gb" | "gib" => Some((KIB * KIB * KIB, "GB")),
        "tb" | "tib" => Some((KIB * KIB * KIB * KIB, "TB")),
        "pb" | "pib" => Some((KIB * KIB * KIB * KIB * KIB, "PB")),
        _ => None,
    }
}

fn convert_data_storage(value: f64, from: &str, to: &str) -> Option<(f64, &'static str)> {
    let (from_b, from_lbl) = data_to_bytes(from)?;
    let (to_b, to_lbl) = data_to_bytes(to)?;
    if from_lbl == to_lbl {
        return None;
    }
    Some((value * from_b / to_b, to_lbl))
}

fn timezone_offset_minutes(tz: &str) -> Option<(i32, &'static str)> {
    match tz.to_ascii_lowercase().as_str() {
        "utc" => Some((0, "UTC")),
        "gmt" => Some((0, "GMT")),
        "wet" => Some((0, "WET")),
        "west" | "bst" => Some((60, "BST")),
        "cet" => Some((60, "CET")),
        "cest" => Some((120, "CEST")),
        "eet" => Some((120, "EET")),
        "eest" => Some((180, "EEST")),
        "msk" => Some((180, "MSK")),
        "ist" => Some((330, "IST")),
        "sgt" => Some((480, "SGT")),
        "hkt" => Some((480, "HKT")),
        "jst" => Some((540, "JST")),
        "kst" => Some((540, "KST")),
        "aest" => Some((600, "AEST")),
        "aedt" => Some((660, "AEDT")),
        "nzst" => Some((720, "NZST")),
        "nzdt" => Some((780, "NZDT")),
        "nst" => Some((-210, "NST")),
        "ast" => Some((-240, "AST")),
        "adt" | "brt" | "art" => Some((-180, "BRT")),
        "edt" => Some((-240, "EDT")),
        "est" => Some((-300, "EST")),
        "cdt" => Some((-300, "CDT")),
        "cst" => Some((-360, "CST")),
        "mdt" => Some((-360, "MDT")),
        "mst" => Some((-420, "MST")),
        "pdt" => Some((-420, "PDT")),
        "pst" => Some((-480, "PST")),
        "akdt" => Some((-480, "AKDT")),
        "akst" => Some((-540, "AKST")),
        "hst" => Some((-600, "HST")),
        _ => None,
    }
}

fn try_convert_timezone(lhs: &str, rhs: &str, full_expr: &str) -> Option<CalcResult> {
    let (to_offset, to_label) = timezone_offset_minutes(rhs)?;

    // Split `lhs` into `<time> <from_tz>` (e.g., `"3pm est"`, `"3:30 pm est"`, `"14:00 utc"`).
    let parts: Vec<&str> = lhs.split_whitespace().collect();
    if parts.len() < 2 || parts.len() > 3 {
        return None;
    }
    let from_tz_token = *parts.last()?;
    let (from_offset, _) = timezone_offset_minutes(from_tz_token)?;
    let time_part = parts[..parts.len() - 1].join(" ");
    let src_minutes = parse_time_of_day_minutes(&time_part)?;

    let total_min = src_minutes - from_offset + to_offset;
    let day_shift = total_min.div_euclid(1440);
    let target_min = total_min.rem_euclid(1440);
    let hour24 = target_min / 60;
    let minute = target_min % 60;

    let (hour12, meridiem) = match hour24 {
        0 => (12, "AM"),
        1..=11 => (hour24, "AM"),
        12 => (12, "PM"),
        _ => (hour24 - 12, "PM"),
    };

    let day_suffix = match day_shift {
        0 => "",
        1 => " (+1 day)",
        -1 => " (prev day)",
        d if d > 1 => " (+days)",
        _ => " (-days)",
    };

    let formatted = format!("{hour12}:{minute:02} {meridiem} {to_label}{day_suffix}");
    Some(CalcResult {
        expression: full_expr.to_string(),
        display: formatted.clone(),
        copy_value: formatted,
    })
}

fn parse_time_of_day_minutes(raw: &str) -> Option<i32> {
    let lower = raw.trim().to_ascii_lowercase();
    let (body, meridiem) = if let Some(b) = lower.strip_suffix("am") {
        (b.trim(), Some(false))
    } else if let Some(b) = lower.strip_suffix("pm") {
        (b.trim(), Some(true))
    } else {
        (lower.as_str(), None)
    };

    let (hour, minute): (i32, i32) = if let Some((h, m)) = body.split_once(':') {
        (h.trim().parse().ok()?, m.trim().parse().ok()?)
    } else if meridiem.is_some() {
        (body.parse().ok()?, 0)
    } else {
        return None;
    };

    if !(0..=59).contains(&minute) {
        return None;
    }

    let hour24 = match meridiem {
        Some(false) => {
            if !(1..=12).contains(&hour) {
                return None;
            }
            if hour == 12 { 0 } else { hour }
        }
        Some(true) => {
            if !(1..=12).contains(&hour) {
                return None;
            }
            if hour == 12 { 12 } else { hour + 12 }
        }
        None => {
            if !(0..=23).contains(&hour) {
                return None;
            }
            hour
        }
    };

    Some(hour24 * 60 + minute)
}

fn evaluate_with_fend(trimmed: &str, reject_identity: bool) -> Option<CalcResult> {
    let mut ctx = fend_core::Context::new();
    let interrupt = TimeoutInterrupt::new(EVAL_TIMEOUT);
    let raw = fend_core::evaluate_with_interrupt(trimmed, &mut ctx, &interrupt).ok()?;
    let output = raw.get_main_result().trim();

    if output.is_empty() || output.contains('\n') {
        return None;
    }

    if reject_identity && normalize_for_identity(output) == normalize_for_identity(trimmed) {
        return None;
    }

    let (display, copy_value) = if let Some(stripped) = output.strip_prefix("approx. ") {
        (format!("≈ {stripped}"), stripped.to_string())
    } else {
        (output.to_string(), output.to_string())
    };

    Some(CalcResult {
        expression: trimmed.to_string(),
        display,
        copy_value,
    })
}

fn normalize_for_identity(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase()
}

fn looks_like_math_expression(input: &str) -> bool {
    if input.len() < 2 || input.len() > MAX_QUERY_LEN {
        return false;
    }

    if input.contains('\\') || input.contains("://") {
        return false;
    }

    let lower = input.to_ascii_lowercase();
    if lower.ends_with(".exe") || lower.ends_with(".lnk") || lower.ends_with(".bat") {
        return false;
    }

    let has_digit = input.chars().any(|c| c.is_ascii_digit());
    let has_operator = input
        .chars()
        .any(|c| matches!(c, '+' | '-' | '*' | '/' | '^' | '%' | '!' | '×' | '÷'));
    let has_parens = input.contains('(') && input.contains(')');
    let has_radix_prefix =
        lower.starts_with("0x") || lower.starts_with("0b") || lower.starts_with("0o");
    let has_conversion_keyword = lower.contains(" to ")
        || lower.contains(" in ")
        || lower.contains(" as ")
        || lower.contains(" of ");

    if is_bare_number(input) {
        return false;
    }

    if has_digit {
        has_operator || has_parens || has_radix_prefix || has_conversion_keyword
    } else {
        has_parens && (has_operator || is_known_math_call(&lower))
    }
}

fn is_bare_number(s: &str) -> bool {
    let body = s
        .strip_prefix('-')
        .or_else(|| s.strip_prefix('+'))
        .unwrap_or(s);
    if body.is_empty() {
        return false;
    }
    let mut dot_seen = false;
    let mut digit_seen = false;
    for c in body.chars() {
        if c.is_ascii_digit() || c == '_' || c == ',' {
            if c.is_ascii_digit() {
                digit_seen = true;
            }
        } else if c == '.' && !dot_seen {
            dot_seen = true;
        } else {
            return false;
        }
    }
    digit_seen
}

fn is_known_math_call(lower: &str) -> bool {
    const FUNCS: &[&str] = &[
        "sin(", "cos(", "tan(", "asin(", "acos(", "atan(", "sinh(", "cosh(", "tanh(", "sqrt(",
        "cbrt(", "ln(", "log(", "log2(", "log10(", "abs(", "exp(", "floor(", "ceil(", "round(",
    ];
    FUNCS.iter().any(|prefix| lower.contains(prefix))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_common_math_and_conversions() {
        let r1 = evaluate("145 * 1.08").expect("145 * 1.08 should evaluate");
        assert_eq!(r1.copy_value, "156.6");

        let r2 = evaluate("(250 + 50) / 3").expect("(250 + 50) / 3 should evaluate");
        assert_eq!(r2.copy_value, "100");

        let r3 = evaluate("sqrt(144)").expect("sqrt(144) should evaluate");
        assert_eq!(r3.copy_value, "12");

        let r4 = evaluate("2^10").expect("2^10 should evaluate");
        assert_eq!(r4.copy_value, "1024");

        let r5 = evaluate("20% of 150").expect("20% of 150 should evaluate");
        assert_eq!(r5.copy_value, "30");

        let r6 = evaluate("0xff to decimal").expect("0xff to decimal should evaluate");
        assert_eq!(r6.copy_value, "255");

        let r7 = evaluate("10 km to miles").expect("10 km to miles should evaluate");
        assert_eq!(r7.copy_value, "6.21 mi");
    }

    #[test]
    fn evaluates_smart_unit_and_timezone_conversions() {
        // Temperature
        assert_eq!(evaluate("75f to c").unwrap().copy_value, "23.89 °C");
        assert_eq!(evaluate("22c in f").unwrap().copy_value, "71.6 °F");
        assert_eq!(evaluate("300k to c").unwrap().copy_value, "26.85 °C");

        // Length & Weight
        assert_eq!(evaluate("6ft to cm").unwrap().copy_value, "182.88 cm");
        assert_eq!(evaluate("10km to mi").unwrap().copy_value, "6.21 mi");
        assert_eq!(evaluate("180lb to kg").unwrap().copy_value, "81.65 kg");
        assert_eq!(evaluate("500g to oz").unwrap().copy_value, "17.64 oz");

        // Data Storage
        assert_eq!(evaluate("2.5gb to mb").unwrap().copy_value, "2560 MB");
        assert_eq!(evaluate("1tb to gb").unwrap().copy_value, "1024 GB");
        assert_eq!(evaluate("512mb to kb").unwrap().copy_value, "524288 KB");

        // Timezones
        assert_eq!(evaluate("3pm est to cst").unwrap().copy_value, "2:00 PM CST");
        assert_eq!(
            evaluate("14:00 utc to pst").unwrap().copy_value,
            "6:00 AM PST"
        );
        assert_eq!(
            evaluate("9am jst to cst").unwrap().copy_value,
            "6:00 PM CST (prev day)"
        );
        assert_eq!(
            evaluate("12pm gmt to edt").unwrap().copy_value,
            "8:00 AM EDT"
        );
    }

    #[test]
    fn ignores_non_math_queries_and_bare_numbers() {
        assert!(evaluate("").is_none());
        assert!(evaluate("notepad").is_none());
        assert!(evaluate("visual studio code").is_none());
        assert!(evaluate("pi").is_none());
        assert!(evaluate("e").is_none());
        assert!(evaluate("42").is_none());
        assert!(evaluate("3.14159").is_none());
        assert!(evaluate("C:\\Windows\\notepad.exe").is_none());
        assert!(evaluate("10 kg").is_none());
    }

    #[test]
    fn slash_mode_evaluates_explicit_constants_and_returns_copy_action() {
        let mut calc_mod = CalculatorModule::new();
        let results = calc_mod.query("pi", true);
        assert_eq!(results.len(), 1);
        assert!(results[0].action_id.starts_with("3.14159"));
        assert_eq!(
            calc_mod.execute(&results[0].action_id),
            ModuleAction::CopyAndHide(results[0].action_id.clone())
        );
    }
}
