use std::time::{Duration, Instant};

use chrono::{
    DateTime, Duration as ChronoDuration, Local, NaiveDateTime, TimeZone, Timelike, Utc,
};
use chrono_tz::{OffsetName, Tz};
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
    if trimmed.len() < 2 || trimmed.len() > MAX_QUERY_LEN {
        return None;
    }

    if looks_like_path_or_url(trimmed) {
        return None;
    }

    // Current-time lookups (`time in germany`, `now in tokyo`, `what time is it in uk?`) have
    // no digits, so check them before the strict numeric-digit math guard.
    if let Some(now_res) = try_current_time_lookup(trimmed) {
        return Some(now_res);
    }

    // Strict false-positive guard: passive evaluation requires at least one numeric digit.
    if !trimmed.bytes().any(|b| b.is_ascii_digit()) {
        return None;
    }

    let cleaned = strip_casual_framing(trimmed);
    if cleaned.is_empty() || !cleaned.bytes().any(|b| b.is_ascii_digit()) {
        return None;
    }

    let num_cleaned = clean_number_formatting(&cleaned);
    if let Some(conv) = try_smart_convert(&num_cleaned, &cleaned) {
        return Some(conv);
    }

    let normalized = normalize_math_expression(&num_cleaned);
    if !looks_like_math_expression(&normalized) {
        return None;
    }
    evaluate_with_fend(&normalized, &cleaned, true)
}

/// Evaluates an explicit `/calc <expr>` query with relaxed filtering (allowing e.g. `/calc pi`).
pub fn evaluate_explicit(query: &str) -> Option<CalcResult> {
    let trimmed = query.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_QUERY_LEN {
        return None;
    }

    if let Some(now_res) = try_current_time_lookup(trimmed) {
        return Some(now_res);
    }

    let cleaned = strip_casual_framing(trimmed);
    if cleaned.is_empty() {
        return None;
    }

    let num_cleaned = clean_number_formatting(&cleaned);
    if let Some(conv) = try_smart_convert(&num_cleaned, &cleaned) {
        return Some(conv);
    }

    let normalized = normalize_math_expression(&num_cleaned);
    evaluate_with_fend(&normalized, &cleaned, false)
}

// ============================================================================
// Zero-Dependency Natural-Language Math Pre-Parser Normalization
// ============================================================================

fn looks_like_path_or_url(input: &str) -> bool {
    if input.contains('\\') || input.contains("://") {
        return true;
    }
    let lower = input.to_ascii_lowercase();
    lower.ends_with(".exe") || lower.ends_with(".lnk") || lower.ends_with(".bat")
}

/// Strips optional casual leading phrases (`what is`, `what's`, `calculate`, `convert`)
/// and trailing `?` or `=` characters.
fn strip_casual_framing(input: &str) -> String {
    let mut s = input.trim();
    loop {
        let mut stripped = false;
        let lower = s.to_ascii_lowercase();
        for prefix in [
            "what is ",
            "what's ",
            "what\u{2019}s ",
            "calculate ",
            "convert ",
        ] {
            if lower.starts_with(prefix) && s.is_char_boundary(prefix.len()) {
                s = s[prefix.len()..].trim_start();
                stripped = true;
                break;
            }
        }
        if !stripped {
            break;
        }
    }

    // Also allow `"what is the square root of 144?"` -> `"square root of 144"`.
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("the square root of ") || lower.starts_with("the sqrt of ") {
        s = s[4..].trim_start();
    }

    s.trim_end_matches(|c: char| c.is_whitespace() || c == '?' || c == '=')
        .trim()
        .to_string()
}

/// Strips thousands commas inside numbers (`1,250` -> `1250`) and optional `$` prefixes
/// immediately preceding numeric tokens (`$1,200 + 15%` -> `1200 + 15%`).
fn clean_number_formatting(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        let b = bytes[i];
        // Strip `$` when directly before a numeric digit or decimal point+digit (`$1200`, `$.50`).
        if b == b'$' {
            let next_is_num = bytes.get(i + 1).is_some_and(u8::is_ascii_digit)
                || (bytes.get(i + 1) == Some(&b'.')
                    && bytes.get(i + 2).is_some_and(u8::is_ascii_digit));
            if next_is_num {
                i += 1;
                continue;
            }
        }

        // Strip thousands separator `,` between digits (`d,ddd` not followed by a 4th digit).
        if b == b','
            && i > 0
            && bytes[i - 1].is_ascii_digit()
            && i + 3 < bytes.len()
            && bytes[i + 1].is_ascii_digit()
            && bytes[i + 2].is_ascii_digit()
            && bytes[i + 3].is_ascii_digit()
            && !bytes.get(i + 4).is_some_and(u8::is_ascii_digit)
        {
            i += 1;
            continue;
        }

        if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    out
}

/// Rewrites natural-language math phrases, postfix powers, roots, standalone/compact `x`,
/// and human percentage math into clean arithmetic expressions for `fend-core`.
fn normalize_math_expression(input: &str) -> String {
    let mut s = collapse_spaces(input);

    // 1. Roots: `square root of <n>` / `sqrt of <n>` -> `sqrt(<n>)`
    s = rewrite_prefix_root(&s, "square root of ");
    s = rewrite_prefix_root(&s, "sqrt of ");

    // 2. Postfix powers: `<n> squared` -> `<n>^2`, `<n> cubed` -> `<n>^3`
    s = rewrite_postfix_power(&s, "squared", "^2");
    s = rewrite_postfix_power(&s, "cubed", "^3");

    // 3. Multi-word & single-word operators (word-boundary aware)
    s = replace_word_phrase(&s, "to the power of", " ^ ");
    s = replace_word_phrase(&s, "multiplied by", " * ");
    s = replace_word_phrase(&s, "multiply by", " * ");
    s = replace_word_phrase(&s, "divided by", " / ");
    s = replace_word_phrase(&s, "divide by", " / ");
    s = replace_word_phrase(&s, "times", " * ");
    s = replace_word_phrase(&s, "plus", " + ");
    s = replace_word_phrase(&s, "minus", " - ");

    // 4. Context-gated `over` and `x` between numbers/parenthesized expressions
    s = replace_between_numbers_word(&s, "over", " / ");
    s = replace_between_numbers_word(&s, "x", " * ");
    s = rewrite_compact_x_multiplication(&s);

    // 5. Human percentage math (`<p>% of <n>` first so `100 + 20% of 50` groups naturally)
    s = rewrite_percent_of(&s);
    s = rewrite_percent_add_sub(&s);

    collapse_spaces(&s)
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn replace_word_phrase(input: &str, phrase_lower: &str, replacement: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let pat = phrase_lower.as_bytes();
    if pat.is_empty() || bytes.len() < pat.len() {
        return input.to_string();
    }

    let mut out = String::with_capacity(input.len() + 8);
    let mut i = 0;
    while i < bytes.len() {
        if i + pat.len() <= bytes.len() && &bytes[i..i + pat.len()] == pat {
            let left_ok = i == 0 || !is_word_byte(bytes[i - 1]);
            let right_ok = i + pat.len() == bytes.len() || !is_word_byte(bytes[i + pat.len()]);
            if left_ok && right_ok {
                out.push_str(replacement);
                i += pat.len();
                continue;
            }
        }
        if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

/// Replaces a standalone word (`over`, `x`) ONLY when immediately preceded by a numeric/closing
/// operand and immediately followed by a numeric/opening operand.
fn replace_between_numbers_word(input: &str, word_lower: &str, replacement: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let pat = word_lower.as_bytes();
    if pat.is_empty() || bytes.len() < pat.len() {
        return input.to_string();
    }

    let mut out = String::with_capacity(input.len() + 8);
    let mut i = 0;
    while i < bytes.len() {
        if i + pat.len() <= bytes.len() && &bytes[i..i + pat.len()] == pat {
            let left_boundary = i == 0 || !is_word_byte(bytes[i - 1]);
            let right_boundary = i + pat.len() == bytes.len() || !is_word_byte(bytes[i + pat.len()]);
            if left_boundary && right_boundary {
                let prev_non_ws = bytes[..i].iter().rev().find(|b| !b.is_ascii_whitespace()).copied();
                let mut after = i + pat.len();
                while after < bytes.len() && bytes[after].is_ascii_whitespace() {
                    after += 1;
                }
                let prev_is_operand =
                    prev_non_ws.is_some_and(|b| b.is_ascii_digit() || b == b')' || b == b'%');
                let next_is_operand = bytes.get(after).is_some_and(|&b| {
                    b.is_ascii_digit()
                        || b == b'('
                        || b == b'.'
                        || ((b == b'-' || b == b'+')
                            && bytes.get(after + 1).is_some_and(u8::is_ascii_digit))
                });
                if prev_is_operand && next_is_operand {
                    out.push_str(replacement);
                    i += pat.len();
                    continue;
                }
            }
        }
        if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

/// Rewrites compact `<num>x<num>` multiplication (`5x4`, `1920x1080`, `2x3x4`) into `5 * 4`,
/// while preserving hexadecimal literals (`0xff`, `0x10`) and alphanumeric app names (`DirectX12`).
fn rewrite_compact_x_multiplication(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    let bytes = input.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i].is_ascii_alphanumeric() || bytes[i] == b'.' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'.') {
                i += 1;
            }
            let token = &input[start..i];
            if let Some(expanded) = try_expand_compact_x_token(token) {
                out.push_str(&expanded);
            } else {
                out.push_str(token);
            }
        } else if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn try_expand_compact_x_token(token: &str) -> Option<String> {
    let lower = token.to_ascii_lowercase();
    if lower.starts_with("0x") || !lower.contains('x') {
        return None;
    }
    let parts: Vec<&str> = token.split(['x', 'X']).collect();
    if parts.len() < 2 {
        return None;
    }
    if parts.iter().all(|p| is_simple_unsigned_number(p)) {
        Some(parts.join(" * "))
    } else {
        None
    }
}

fn is_simple_unsigned_number(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    let mut dot_seen = false;
    let mut digit_seen = false;
    for b in s.bytes() {
        if b.is_ascii_digit() {
            digit_seen = true;
        } else if b == b'.' && !dot_seen {
            dot_seen = true;
        } else {
            return false;
        }
    }
    digit_seen
}

/// Rewrites `square root of <operand>` / `sqrt of <operand>` -> `sqrt(<operand>)`.
fn rewrite_prefix_root(input: &str, phrase_lower: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let pat = phrase_lower.as_bytes();
    if bytes.len() < pat.len() {
        return input.to_string();
    }

    let mut out = String::with_capacity(input.len() + 8);
    let mut i = 0;
    while i < bytes.len() {
        if i + pat.len() <= bytes.len()
            && &bytes[i..i + pat.len()] == pat
            && (i == 0 || !is_word_byte(bytes[i - 1]))
        {
            let mut arg_start = i + pat.len();
            while arg_start < bytes.len() && bytes[arg_start].is_ascii_whitespace() {
                arg_start += 1;
            }
            if let Some(arg_end) = scan_right_operand(input, arg_start) {
                let arg = &input[arg_start..arg_end];
                out.push_str("sqrt(");
                out.push_str(arg);
                out.push(')');
                i = arg_end;
                continue;
            }
        }
        if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

/// Rewrites `<operand> squared` -> `<operand>^2` and `<operand> cubed` -> `<operand>^3`.
fn rewrite_postfix_power(input: &str, keyword_lower: &str, suffix: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let pat = keyword_lower.as_bytes();
    if bytes.len() < pat.len() {
        return input.to_string();
    }

    let mut out = String::with_capacity(input.len() + 4);
    let mut i = 0;
    while i < bytes.len() {
        if i + pat.len() <= bytes.len() && &bytes[i..i + pat.len()] == pat {
            let left_boundary = i > 0 && !is_word_byte(bytes[i - 1]);
            let right_boundary = i + pat.len() == bytes.len() || !is_word_byte(bytes[i + pat.len()]);
            if left_boundary && right_boundary {
                let trimmed_len = out.trim_end().len();
                let prev_ch = out.as_bytes()[..trimmed_len].last().copied();
                if prev_ch.is_some_and(|b| b.is_ascii_digit() || b == b')') {
                    out.truncate(trimmed_len);
                    out.push_str(suffix);
                    i += pat.len();
                    continue;
                }
            }
        }
        if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

/// Rewrites `<p>% of <n>` -> `(<p> / 100) * <n>`.
fn rewrite_percent_of(input: &str) -> String {
    let mut cur = input.to_string();
    for _ in 0..8 {
        let lower = cur.to_ascii_lowercase();
        let bytes = lower.as_bytes();
        let mut replaced = None;

        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' {
                let mut after = i + 1;
                while after < bytes.len() && bytes[after].is_ascii_whitespace() {
                    after += 1;
                }
                if after + 2 <= bytes.len()
                    && &bytes[after..after + 2] == b"of"
                    && (after + 2 < bytes.len() && bytes[after + 2].is_ascii_whitespace())
                {
                    let mut rhs_start = after + 2;
                    while rhs_start < bytes.len() && bytes[rhs_start].is_ascii_whitespace() {
                        rhs_start += 1;
                    }
                    if let (Some(lhs_start), Some(rhs_end)) = (
                        scan_left_number(&cur, i),
                        scan_right_operand(&cur, rhs_start),
                    ) {
                        let p = cur[lhs_start..i].trim();
                        let n = cur[rhs_start..rhs_end].trim();
                        let mut next = String::with_capacity(cur.len() + 16);
                        next.push_str(&cur[..lhs_start]);
                        next.push_str(&format!("({p} / 100) * {n}"));
                        next.push_str(&cur[rhs_end..]);
                        replaced = Some(next);
                        break;
                    }
                }
            }
            i += 1;
        }

        if let Some(next) = replaced {
            cur = next;
        } else {
            break;
        }
    }
    cur
}

/// Rewrites `<n> + <p>%` -> `<n> * (1 + <p> / 100)` and `<n> - <p>%` -> `<n> * (1 - <p> / 100)`.
fn rewrite_percent_add_sub(input: &str) -> String {
    let mut cur = input.to_string();
    for _ in 0..8 {
        let bytes = cur.as_bytes();
        let mut replaced = None;

        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%'
                && let Some(p_start) = scan_left_number(&cur, i)
            {
                // Walk left over whitespace to find `+` or `-`.
                let mut op_pos = p_start;
                while op_pos > 0 && bytes[op_pos - 1].is_ascii_whitespace() {
                    op_pos -= 1;
                }
                if op_pos > 0 && (bytes[op_pos - 1] == b'+' || bytes[op_pos - 1] == b'-') {
                    let op_char = bytes[op_pos - 1] as char;
                    let mut lhs_end = op_pos - 1;
                    while lhs_end > 0 && bytes[lhs_end - 1].is_ascii_whitespace() {
                        lhs_end -= 1;
                    }
                    if let Some(lhs_start) = scan_left_operand(&cur, lhs_end) {
                        let n = cur[lhs_start..lhs_end].trim();
                        let p = cur[p_start..i].trim();
                        let mut next = String::with_capacity(cur.len() + 20);
                        next.push_str(&cur[..lhs_start]);
                        next.push_str(&format!("{n} * (1 {op_char} {p} / 100)"));
                        next.push_str(&cur[i + 1..]);
                        replaced = Some(next);
                        break;
                    }
                }
            }
            i += 1;
        }

        if let Some(next) = replaced {
            cur = next;
        } else {
            break;
        }
    }
    cur
}

/// Scans backwards from `end` to find the start of an unsigned number literal (e.g. `20`, `7.5`).
fn scan_left_number(input: &str, end: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut pos = end;
    while pos > 0 && bytes[pos - 1].is_ascii_whitespace() {
        pos -= 1;
    }
    let num_end = pos;
    let mut dot_seen = false;
    let mut digit_seen = false;
    while pos > 0 {
        let b = bytes[pos - 1];
        if b.is_ascii_digit() {
            digit_seen = true;
            pos -= 1;
        } else if b == b'.' && !dot_seen {
            dot_seen = true;
            pos -= 1;
        } else {
            break;
        }
    }
    if digit_seen && pos < num_end {
        Some(pos)
    } else {
        None
    }
}

/// Scans backwards from `end` to find either a balanced `(...)` group or a number literal.
fn scan_left_operand(input: &str, end: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    if end == 0 {
        return None;
    }
    if bytes[end - 1] == b')' {
        let mut depth = 0i32;
        let mut pos = end;
        while pos > 0 {
            pos -= 1;
            match bytes[pos] {
                b')' => depth += 1,
                b'(' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(pos);
                    }
                }
                _ => {}
            }
        }
        return None;
    }
    scan_left_number(input, end)
}

/// Scans forward from `start` to find either a balanced `(...)` group or a signed number literal.
fn scan_right_operand(input: &str, start: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    if start >= bytes.len() {
        return None;
    }
    if bytes[start] == b'(' {
        let mut depth = 0i32;
        let mut pos = start;
        while pos < bytes.len() {
            match bytes[pos] {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(pos + 1);
                    }
                }
                _ => {}
            }
            pos += 1;
        }
        return None;
    }

    let mut pos = start;
    if bytes[pos] == b'-' || bytes[pos] == b'+' {
        pos += 1;
    }
    let mut dot_seen = false;
    let mut digit_seen = false;
    while pos < bytes.len() {
        let b = bytes[pos];
        if b.is_ascii_digit() {
            digit_seen = true;
            pos += 1;
        } else if b == b'.' && !dot_seen {
            dot_seen = true;
            pos += 1;
        } else {
            break;
        }
    }
    digit_seen.then_some(pos)
}

fn collapse_spaces(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_ws = false;
    for ch in input.trim().chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out
}

// ============================================================================
// Offline Smart Converter (Temperature, Length, Weight, Data Storage, Timezones)
// ============================================================================

fn try_smart_convert(input: &str, display_expr: &str) -> Option<CalcResult> {
    if input.len() < 4 || input.len() > MAX_QUERY_LEN {
        return None;
    }
    let (lhs_raw, rhs_raw) = split_conversion_connector(input)?;
    let lhs = lhs_raw.trim();
    let rhs = rhs_raw.trim();
    if lhs.is_empty() || rhs.is_empty() {
        return None;
    }

    if let Some(tz_res) = try_convert_timezone(lhs, rhs, display_expr) {
        return Some(tz_res);
    }

    let (value, from_unit) = parse_value_and_unit(lhs)?;
    let to_unit = normalize_unit_token(rhs);
    if from_unit.is_empty() || to_unit.is_empty() {
        return None;
    }

    if let Some((converted, unit_label)) = convert_temperature(value, &from_unit, &to_unit) {
        let formatted = format!("{} {unit_label}", format_number(converted));
        return Some(CalcResult {
            expression: display_expr.to_string(),
            display: formatted.clone(),
            copy_value: formatted,
        });
    }

    if let Some((converted, unit_label)) = convert_length(value, &from_unit, &to_unit) {
        let formatted = format!("{} {unit_label}", format_number(converted));
        return Some(CalcResult {
            expression: display_expr.to_string(),
            display: formatted.clone(),
            copy_value: formatted,
        });
    }

    if let Some((converted, unit_label)) = convert_weight(value, &from_unit, &to_unit) {
        let formatted = format!("{} {unit_label}", format_number(converted));
        return Some(CalcResult {
            expression: display_expr.to_string(),
            display: formatted.clone(),
            copy_value: formatted,
        });
    }

    if let Some((converted, unit_label)) = convert_data_storage(value, &from_unit, &to_unit) {
        let formatted = format!("{} {unit_label}", format_number(converted));
        return Some(CalcResult {
            expression: display_expr.to_string(),
            display: formatted.clone(),
            copy_value: formatted,
        });
    }

    None
}

fn split_conversion_connector(input: &str) -> Option<(&str, &str)> {
    let lower = input.to_ascii_lowercase();
    for sep in [" into ", " to ", " in ", " as ", " -> "] {
        if let Some(pos) = lower.rfind(sep) {
            return Some((&input[..pos], &input[pos + sep.len()..]));
        }
    }
    None
}

fn normalize_unit_token(raw: &str) -> String {
    let mut s = raw.trim().trim_start_matches('°').trim().to_ascii_lowercase();
    for prefix in ["degrees ", "degree ", "deg "] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim().to_string();
            break;
        }
    }
    s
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
    let unit = normalize_unit_token(&s[split_idx..]);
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
        "k" | "kelvin" | "kelvins" => Some(("k", "K")),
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
        "mm" | "millimeter" | "millimeters" | "millimetre" | "millimetres" => Some((0.001, "mm")),
        "cm" | "centimeter" | "centimeters" | "centimetre" | "centimetres" => Some((0.01, "cm")),
        "m" | "meter" | "meters" | "metre" | "metres" => Some((1.0, "m")),
        "km" | "kilometer" | "kilometers" | "kilometre" | "kilometres" => Some((1000.0, "km")),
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
        "kb" | "kib" | "kilobyte" | "kilobytes" => Some((KIB, "KB")),
        "mb" | "mib" | "megabyte" | "megabytes" => Some((KIB * KIB, "MB")),
        "gb" | "gib" | "gigabyte" | "gigabytes" => Some((KIB * KIB * KIB, "GB")),
        "tb" | "tib" | "terabyte" | "terabytes" => Some((KIB * KIB * KIB * KIB, "TB")),
        "pb" | "pib" | "petabyte" | "petabytes" => Some((KIB * KIB * KIB * KIB * KIB, "PB")),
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

/// Resolves standard timezone abbreviations and all ~195 sovereign countries (plus major
/// territories and common aliases) into an offline IANA `chrono_tz::Tz` via a pure static
/// `match` table (zero `HashMap`, zero runtime heap overhead, automatic DST).
pub fn resolve_timezone(token: &str) -> Option<Tz> {
    let normalized = collapse_spaces(token).to_lowercase();
    let key = normalized.strip_prefix("the ").unwrap_or(&normalized);

    let tz = match key {
        // Standard timezone abbreviations
        "utc" => Tz::UTC,
        "gmt" => Tz::GMT,
        "est" | "edt" | "et" => Tz::America__New_York,
        "cst" | "cdt" | "ct" => Tz::America__Chicago,
        "mst" | "mdt" | "mt" => Tz::America__Denver,
        "pst" | "pdt" | "pt" => Tz::America__Los_Angeles,
        "akst" | "akdt" => Tz::America__Anchorage,
        "hst" => Tz::Pacific__Honolulu,
        "cet" | "cest" => Tz::Europe__Berlin,
        "wet" | "west" => Tz::Europe__Lisbon,
        "eet" | "eest" => Tz::Europe__Athens,
        "bst" => Tz::Europe__London,
        "ist" => Tz::Asia__Kolkata,
        "jst" => Tz::Asia__Tokyo,
        "kst" => Tz::Asia__Seoul,
        "sgt" => Tz::Asia__Singapore,
        "hkt" => Tz::Asia__Hong_Kong,
        "aest" | "aedt" => Tz::Australia__Sydney,
        "acst" | "acdt" => Tz::Australia__Adelaide,
        "awst" => Tz::Australia__Perth,
        "nzst" | "nzdt" => Tz::Pacific__Auckland,
        "brt" => Tz::America__Sao_Paulo,
        "art" => Tz::America__Argentina__Buenos_Aires,
        "sast" => Tz::Africa__Johannesburg,
        "eat" => Tz::Africa__Nairobi,
        "wat" => Tz::Africa__Lagos,
        "msk" => Tz::Europe__Moscow,
        "gst" => Tz::Asia__Dubai,

        // All ~195 sovereign countries + common aliases & major territories (A–Z)
        "afghanistan" => Tz::Asia__Kabul,
        "albania" => Tz::Europe__Tirane,
        "algeria" => Tz::Africa__Algiers,
        "andorra" => Tz::Europe__Andorra,
        "angola" => Tz::Africa__Luanda,
        "antigua and barbuda" | "antigua" => Tz::America__Antigua,
        "argentina" => Tz::America__Argentina__Buenos_Aires,
        "armenia" => Tz::Asia__Yerevan,
        "australia" => Tz::Australia__Sydney,
        "austria" => Tz::Europe__Vienna,
        "azerbaijan" => Tz::Asia__Baku,

        "bahamas" => Tz::America__Nassau,
        "bahrain" => Tz::Asia__Bahrain,
        "bangladesh" => Tz::Asia__Dhaka,
        "barbados" => Tz::America__Barbados,
        "belarus" => Tz::Europe__Minsk,
        "belgium" => Tz::Europe__Brussels,
        "belize" => Tz::America__Belize,
        "benin" => Tz::Africa__PortoNovo,
        "bhutan" => Tz::Asia__Thimphu,
        "bolivia" => Tz::America__La_Paz,
        "bosnia and herzegovina" | "bosnia" => Tz::Europe__Sarajevo,
        "botswana" => Tz::Africa__Gaborone,
        "brazil" => Tz::America__Sao_Paulo,
        "brunei" | "brunei darussalam" => Tz::Asia__Brunei,
        "bulgaria" => Tz::Europe__Sofia,
        "burkina faso" => Tz::Africa__Ouagadougou,
        "burundi" => Tz::Africa__Bujumbura,

        "cabo verde" | "cape verde" => Tz::Atlantic__Cape_Verde,
        "cambodia" => Tz::Asia__Phnom_Penh,
        "cameroon" => Tz::Africa__Douala,
        "canada" => Tz::America__Toronto,
        "central african republic" => Tz::Africa__Bangui,
        "chad" => Tz::Africa__Ndjamena,
        "chile" => Tz::America__Santiago,
        "china" => Tz::Asia__Shanghai,
        "colombia" => Tz::America__Bogota,
        "comoros" => Tz::Indian__Comoro,
        "congo" | "republic of the congo" | "republic of congo" => Tz::Africa__Brazzaville,
        "democratic republic of the congo" | "dr congo" | "drc" => Tz::Africa__Kinshasa,
        "costa rica" => Tz::America__Costa_Rica,
        "croatia" => Tz::Europe__Zagreb,
        "cuba" => Tz::America__Havana,
        "cyprus" => Tz::Asia__Nicosia,
        "czechia" | "czech republic" => Tz::Europe__Prague,

        "denmark" => Tz::Europe__Copenhagen,
        "djibouti" => Tz::Africa__Djibouti,
        "dominica" => Tz::America__Dominica,
        "dominican republic" => Tz::America__Santo_Domingo,

        "ecuador" => Tz::America__Guayaquil,
        "egypt" => Tz::Africa__Cairo,
        "el salvador" => Tz::America__El_Salvador,
        "equatorial guinea" => Tz::Africa__Malabo,
        "eritrea" => Tz::Africa__Asmara,
        "estonia" => Tz::Europe__Tallinn,
        "eswatini" | "swaziland" => Tz::Africa__Mbabane,
        "ethiopia" => Tz::Africa__Addis_Ababa,

        "fiji" => Tz::Pacific__Fiji,
        "finland" => Tz::Europe__Helsinki,
        "france" => Tz::Europe__Paris,

        "gabon" => Tz::Africa__Libreville,
        "gambia" => Tz::Africa__Banjul,
        "georgia" => Tz::Asia__Tbilisi,
        "germany" => Tz::Europe__Berlin,
        "ghana" => Tz::Africa__Accra,
        "greece" => Tz::Europe__Athens,
        "greenland" => Tz::America__Nuuk,
        "grenada" => Tz::America__Grenada,
        "guatemala" => Tz::America__Guatemala,
        "guinea" => Tz::Africa__Conakry,
        "guinea-bissau" | "guinea bissau" => Tz::Africa__Bissau,
        "guyana" => Tz::America__Guyana,

        "haiti" => Tz::America__PortauPrince,
        "honduras" => Tz::America__Tegucigalpa,
        "hong kong" => Tz::Asia__Hong_Kong,
        "hungary" => Tz::Europe__Budapest,

        "iceland" => Tz::Atlantic__Reykjavik,
        "india" => Tz::Asia__Kolkata,
        "indonesia" => Tz::Asia__Jakarta,
        "iran" => Tz::Asia__Tehran,
        "iraq" => Tz::Asia__Baghdad,
        "ireland" => Tz::Europe__Dublin,
        "israel" => Tz::Asia__Jerusalem,
        "italy" => Tz::Europe__Rome,
        "ivory coast" | "cote d'ivoire" | "côte d'ivoire" | "cote divoire" => {
            Tz::Africa__Abidjan
        }

        "jamaica" => Tz::America__Jamaica,
        "japan" => Tz::Asia__Tokyo,
        "jordan" => Tz::Asia__Amman,

        "kazakhstan" => Tz::Asia__Almaty,
        "kenya" => Tz::Africa__Nairobi,
        "kiribati" => Tz::Pacific__Tarawa,
        "kosovo" => Tz::Europe__Belgrade,
        "kuwait" => Tz::Asia__Kuwait,
        "kyrgyzstan" => Tz::Asia__Bishkek,

        "laos" => Tz::Asia__Vientiane,
        "latvia" => Tz::Europe__Riga,
        "lebanon" => Tz::Asia__Beirut,
        "lesotho" => Tz::Africa__Maseru,
        "liberia" => Tz::Africa__Monrovia,
        "libya" => Tz::Africa__Tripoli,
        "liechtenstein" => Tz::Europe__Vaduz,
        "lithuania" => Tz::Europe__Vilnius,
        "luxembourg" => Tz::Europe__Luxembourg,

        "macau" | "macao" => Tz::Asia__Macau,
        "madagascar" => Tz::Indian__Antananarivo,
        "malawi" => Tz::Africa__Blantyre,
        "malaysia" => Tz::Asia__Kuala_Lumpur,
        "maldives" => Tz::Indian__Maldives,
        "mali" => Tz::Africa__Bamako,
        "malta" => Tz::Europe__Malta,
        "marshall islands" => Tz::Pacific__Majuro,
        "mauritania" => Tz::Africa__Nouakchott,
        "mauritius" => Tz::Indian__Mauritius,
        "mexico" => Tz::America__Mexico_City,
        "micronesia" => Tz::Pacific__Pohnpei,
        "moldova" => Tz::Europe__Chisinau,
        "monaco" => Tz::Europe__Monaco,
        "mongolia" => Tz::Asia__Ulaanbaatar,
        "montenegro" => Tz::Europe__Podgorica,
        "morocco" => Tz::Africa__Casablanca,
        "mozambique" => Tz::Africa__Maputo,
        "myanmar" | "burma" => Tz::Asia__Yangon,

        "namibia" => Tz::Africa__Windhoek,
        "nauru" => Tz::Pacific__Nauru,
        "nepal" => Tz::Asia__Kathmandu,
        "netherlands" | "holland" => Tz::Europe__Amsterdam,
        "new zealand" | "nz" => Tz::Pacific__Auckland,
        "nicaragua" => Tz::America__Managua,
        "niger" => Tz::Africa__Niamey,
        "nigeria" => Tz::Africa__Lagos,
        "north korea" => Tz::Asia__Pyongyang,
        "north macedonia" | "macedonia" => Tz::Europe__Skopje,
        "norway" => Tz::Europe__Oslo,

        "oman" => Tz::Asia__Muscat,

        "pakistan" => Tz::Asia__Karachi,
        "palau" => Tz::Pacific__Palau,
        "palestine" => Tz::Asia__Gaza,
        "panama" => Tz::America__Panama,
        "papua new guinea" | "png" => Tz::Pacific__Port_Moresby,
        "paraguay" => Tz::America__Asuncion,
        "peru" => Tz::America__Lima,
        "philippines" => Tz::Asia__Manila,
        "poland" => Tz::Europe__Warsaw,
        "portugal" => Tz::Europe__Lisbon,
        "puerto rico" => Tz::America__Puerto_Rico,

        "qatar" => Tz::Asia__Qatar,

        "romania" => Tz::Europe__Bucharest,
        "russia" => Tz::Europe__Moscow,
        "rwanda" => Tz::Africa__Kigali,

        "saint kitts and nevis" | "st kitts and nevis" | "st. kitts and nevis" | "saint kitts" => {
            Tz::America__St_Kitts
        }
        "saint lucia" | "st lucia" | "st. lucia" => Tz::America__St_Lucia,
        "saint vincent and the grenadines" | "st vincent and the grenadines" | "saint vincent"
        | "st vincent" | "st. vincent" => Tz::America__St_Vincent,
        "samoa" => Tz::Pacific__Apia,
        "san marino" => Tz::Europe__San_Marino,
        "sao tome and principe" | "são tomé and príncipe" | "sao tome" => Tz::Africa__Sao_Tome,
        "saudi arabia" => Tz::Asia__Riyadh,
        "senegal" => Tz::Africa__Dakar,
        "serbia" => Tz::Europe__Belgrade,
        "seychelles" => Tz::Indian__Mahe,
        "sierra leone" => Tz::Africa__Freetown,
        "singapore" => Tz::Asia__Singapore,
        "slovakia" => Tz::Europe__Bratislava,
        "slovenia" => Tz::Europe__Ljubljana,
        "solomon islands" => Tz::Pacific__Guadalcanal,
        "somalia" => Tz::Africa__Mogadishu,
        "south africa" => Tz::Africa__Johannesburg,
        "south korea" | "korea" => Tz::Asia__Seoul,
        "south sudan" => Tz::Africa__Juba,
        "spain" => Tz::Europe__Madrid,
        "sri lanka" => Tz::Asia__Colombo,
        "sudan" => Tz::Africa__Khartoum,
        "suriname" => Tz::America__Paramaribo,
        "sweden" => Tz::Europe__Stockholm,
        "switzerland" => Tz::Europe__Zurich,
        "syria" => Tz::Asia__Damascus,

        "taiwan" => Tz::Asia__Taipei,
        "tajikistan" => Tz::Asia__Dushanbe,
        "tanzania" => Tz::Africa__Dar_es_Salaam,
        "thailand" => Tz::Asia__Bangkok,
        "timor-leste" | "timor leste" | "east timor" => Tz::Asia__Dili,
        "togo" => Tz::Africa__Lome,
        "tonga" => Tz::Pacific__Tongatapu,
        "trinidad and tobago" | "trinidad" => Tz::America__Port_of_Spain,
        "tunisia" => Tz::Africa__Tunis,
        "turkey" | "turkiye" | "türkiye" => Tz::Europe__Istanbul,
        "turkmenistan" => Tz::Asia__Ashgabat,
        "tuvalu" => Tz::Pacific__Funafuti,

        "uganda" => Tz::Africa__Kampala,
        "ukraine" => Tz::Europe__Kyiv,
        "united arab emirates" | "uae" => Tz::Asia__Dubai,
        "united kingdom" | "uk" | "great britain" | "britain" | "england" | "scotland"
        | "wales" | "northern ireland" => Tz::Europe__London,
        "united states" | "united states of america" | "us" | "usa" | "america" => {
            Tz::America__New_York
        }
        "uruguay" => Tz::America__Montevideo,
        "uzbekistan" => Tz::Asia__Tashkent,

        "vanuatu" => Tz::Pacific__Efate,
        "vatican city" | "vatican" | "holy see" => Tz::Europe__Vatican,
        "venezuela" => Tz::America__Caracas,
        "vietnam" | "viet nam" => Tz::Asia__Ho_Chi_Minh,

        "yemen" => Tz::Asia__Aden,

        "zambia" => Tz::Africa__Lusaka,
        "zimbabwe" => Tz::Africa__Harare,
        _ => return None,
    };

    Some(tz)
}

/// Handles current-time queries (`time in germany`, `now in tokyo`, `what time is it in uk?`).
fn try_current_time_lookup(input: &str) -> Option<CalcResult> {
    let cleaned = input
        .trim()
        .trim_end_matches(|c: char| c.is_whitespace() || c == '?' || c == '=')
        .trim();
    let collapsed = collapse_spaces(cleaned);
    let lower = collapsed.to_ascii_lowercase();

    let location = [
        "what time is it in ",
        "what's the time in ",
        "what\u{2019}s the time in ",
        "what is the time in ",
        "current time in ",
        "time in ",
        "now in ",
    ]
    .iter()
    .find_map(|prefix| {
        if lower.starts_with(prefix) && collapsed.is_char_boundary(prefix.len()) {
            Some(collapsed[prefix.len()..].trim())
        } else {
            None
        }
    })?;

    if location.is_empty() {
        return None;
    }

    let target_tz = resolve_timezone(location)?;
    let target_dt = Utc::now().with_timezone(&target_tz);
    let formatted = format_tz_time(target_dt, target_tz, 0);

    Some(CalcResult {
        expression: collapsed,
        display: formatted.clone(),
        copy_value: formatted,
    })
}

fn try_convert_timezone(lhs: &str, rhs: &str, full_expr: &str) -> Option<CalcResult> {
    let target_tz = resolve_timezone(rhs)?;
    let (hour24, minute, src_tz_raw) = split_leading_time(lhs)?;

    let (target_dt, day_shift) = if src_tz_raw.is_empty() {
        // Implicit local source timezone (`5 am to uk`, `8 pm to singapore`, `18:00 to japan`).
        let local_now = Local::now();
        let naive = local_now.date_naive().and_hms_opt(hour24, minute, 0)?;
        let src_dt = resolve_datetime_in_tz(&Local, naive)?;
        let target_dt = src_dt.with_timezone(&target_tz);
        let day_shift = (target_dt.date_naive() - src_dt.date_naive()).num_days();
        (target_dt, day_shift)
    } else {
        // Explicit source timezone (`9 pm cst to germany`, `14:30 tokyo to new york`).
        let src_tz = resolve_timezone(src_tz_raw)?;
        let src_now = Utc::now().with_timezone(&src_tz);
        let naive = src_now.date_naive().and_hms_opt(hour24, minute, 0)?;
        let src_dt = resolve_datetime_in_tz(&src_tz, naive)?;
        let target_dt = src_dt.with_timezone(&target_tz);
        let day_shift = (target_dt.date_naive() - src_dt.date_naive()).num_days();
        (target_dt, day_shift)
    };

    let formatted = format_tz_time(target_dt, target_tz, day_shift);
    Some(CalcResult {
        expression: full_expr.to_string(),
        display: formatted.clone(),
        copy_value: formatted,
    })
}

fn resolve_datetime_in_tz<T: TimeZone>(tz: &T, naive: NaiveDateTime) -> Option<DateTime<T>> {
    tz.from_local_datetime(&naive)
        .earliest()
        .or_else(|| tz.from_local_datetime(&naive).latest())
        .or_else(|| {
            // Handle the single non-existent spring-forward DST gap hour gracefully.
            tz.from_local_datetime(&(naive + ChronoDuration::hours(1)))
                .earliest()
        })
}

fn format_tz_time(dt: DateTime<Tz>, tz: Tz, day_shift: i64) -> String {
    let hour24 = dt.hour();
    let minute = dt.minute();

    let (hour12, meridiem) = match hour24 {
        0 => (12, "AM"),
        1..=11 => (hour24, "AM"),
        12 => (12, "PM"),
        _ => (hour24 - 12, "PM"),
    };

    let abbr = active_tz_abbreviation(dt, tz);
    let day_suffix = match day_shift {
        0 => String::new(),
        1 => " (+1 day)".to_string(),
        -1 => " (-1 day)".to_string(),
        d if d > 1 => format!(" (+{d} days)"),
        d => format!(" ({d} days)"),
    };

    format!("{hour12}:{minute:02} {meridiem} {abbr}{day_suffix}")
}

fn active_tz_abbreviation(dt: DateTime<Tz>, tz: Tz) -> String {
    if let Some(abbr) = dt.offset().abbreviation()
        && abbr.bytes().next().is_some_and(|b| b.is_ascii_alphabetic())
    {
        return abbr.to_string();
    }

    // Friendly fallback for IANA zones whose modern tzdb entry uses numeric offsets (`+08`, `+07`, etc.).
    let friendly = match tz {
        Tz::Asia__Singapore => Some("SGT"),
        Tz::Asia__Dubai => Some("GST"),
        Tz::Asia__Manila => Some("PHT"),
        Tz::Asia__Shanghai => Some("CST"),
        Tz::Asia__Hong_Kong => Some("HKT"),
        Tz::Asia__Bangkok | Tz::Asia__Ho_Chi_Minh | Tz::Asia__Phnom_Penh | Tz::Asia__Vientiane => {
            Some("ICT")
        }
        Tz::Asia__Kuala_Lumpur => Some("MYT"),
        Tz::Asia__Jakarta => Some("WIB"),
        Tz::Asia__Taipei => Some("CST"),
        Tz::Europe__Istanbul => Some("TRT"),
        Tz::Europe__Moscow => Some("MSK"),
        Tz::America__Sao_Paulo => Some("BRT"),
        Tz::America__Argentina__Buenos_Aires => Some("ART"),
        _ => None,
    };
    if let Some(label) = friendly {
        return label.to_string();
    }

    if let Some(abbr) = dt.offset().abbreviation() {
        format!("UTC{abbr}")
    } else {
        "UTC".to_string()
    }
}

/// Parses a leading time-of-day expression (`9 pm`, `14:30`, `3pm`, `5 am`, `9:30 am`) and returns
/// `(hour24, minute, remaining_location_slice)`. Word-boundary checks `am`/`pm` so city names like
/// `"14:30 amsterdam"` never lose their leading `"am"`.
fn split_leading_time(raw: &str) -> Option<(u32, u32, &str)> {
    let s = raw.trim();
    let bytes = s.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_digit() {
        return None;
    }

    let mut pos = 0;
    while pos < bytes.len() && bytes[pos].is_ascii_digit() {
        pos += 1;
    }
    let hour: u32 = s[..pos].parse().ok()?;

    let mut has_colon = false;
    let minute: u32 = if pos < bytes.len() && bytes[pos] == b':' {
        has_colon = true;
        pos += 1;
        let min_start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() {
            pos += 1;
        }
        if pos - min_start != 2 {
            return None;
        }
        s[min_start..pos].parse().ok()?
    } else {
        0
    };

    if minute > 59 {
        return None;
    }

    // Optional whitespace before `am` / `pm`.
    let after_digits = pos;
    let mut mer_pos = pos;
    while mer_pos < bytes.len() && bytes[mer_pos].is_ascii_whitespace() {
        mer_pos += 1;
    }

    let meridiem = if mer_pos + 2 <= bytes.len() {
        let two = &s[mer_pos..mer_pos + 2];
        let boundary_ok =
            mer_pos + 2 == bytes.len() || bytes[mer_pos + 2].is_ascii_whitespace();
        if boundary_ok && two.eq_ignore_ascii_case("am") {
            pos = mer_pos + 2;
            Some(false)
        } else if boundary_ok && two.eq_ignore_ascii_case("pm") {
            pos = mer_pos + 2;
            Some(true)
        } else {
            None
        }
    } else {
        None
    };

    // Require either `:MM` or `am`/`pm` so bare numbers (e.g. `10 in uk`) never parse as times.
    if !has_colon && meridiem.is_none() {
        return None;
    }

    // If no meridiem was consumed, ensure the digit token itself ended cleanly at whitespace/end.
    if meridiem.is_none() && after_digits < bytes.len() && !bytes[after_digits].is_ascii_whitespace()
    {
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
            if hour > 23 {
                return None;
            }
            hour
        }
    };

    Some((hour24, minute, s[pos..].trim()))
}

fn evaluate_with_fend(
    expr_to_eval: &str,
    display_expr: &str,
    reject_identity: bool,
) -> Option<CalcResult> {
    let mut ctx = fend_core::Context::new();
    let interrupt = TimeoutInterrupt::new(EVAL_TIMEOUT);
    let raw = fend_core::evaluate_with_interrupt(expr_to_eval, &mut ctx, &interrupt).ok()?;
    let output = raw.get_main_result().trim();

    if output.is_empty() || output.contains('\n') {
        return None;
    }

    if reject_identity && normalize_for_identity(output) == normalize_for_identity(expr_to_eval) {
        return None;
    }

    let (display, copy_value) = if let Some(stripped) = output.strip_prefix("approx. ") {
        (format!("≈ {stripped}"), stripped.to_string())
    } else {
        (output.to_string(), output.to_string())
    };

    Some(CalcResult {
        expression: display_expr.to_string(),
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

    if looks_like_path_or_url(input) {
        return false;
    }

    let has_digit = input.bytes().any(|b| b.is_ascii_digit());
    if !has_digit || is_bare_number(input) {
        return false;
    }

    let lower = input.to_ascii_lowercase();
    let has_operator = input
        .chars()
        .any(|c| matches!(c, '+' | '-' | '*' | '/' | '^' | '%' | '!' | '×' | '÷'));
    let has_parens = input.contains('(') && input.contains(')');
    let has_radix_prefix =
        lower.starts_with("0x") || lower.starts_with("0b") || lower.starts_with("0o");
    let has_conversion_keyword = lower.contains(" to ")
        || lower.contains(" in ")
        || lower.contains(" into ")
        || lower.contains(" as ")
        || lower.contains(" of ");

    has_operator || has_parens || has_radix_prefix || has_conversion_keyword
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

        // Timezones (DST-aware via IANA `chrono-tz`)
        let est_to_cst = evaluate("3pm est to cst").unwrap().copy_value;
        assert!(est_to_cst.starts_with("2:00 PM CS") || est_to_cst.starts_with("2:00 PM CD"));

        let utc_to_pst = evaluate("14:00 utc to pst").unwrap().copy_value;
        assert!(utc_to_pst == "6:00 AM PST" || utc_to_pst == "7:00 AM PDT");

        let jst_to_cst = evaluate("9am jst to cst").unwrap().copy_value;
        assert!(
            jst_to_cst == "6:00 PM CST (-1 day)" || jst_to_cst == "7:00 PM CDT (-1 day)",
            "unexpected jst_to_cst: {jst_to_cst}"
        );

        let gmt_to_ny = evaluate("12pm gmt to edt").unwrap().copy_value;
        assert!(
            gmt_to_ny == "7:00 AM EST" || gmt_to_ny == "8:00 AM EDT",
            "unexpected gmt_to_ny: {gmt_to_ny}"
        );
    }

    #[test]
    fn resolves_worldwide_countries_aliases_local_defaults_and_current_time() {
        // Standard abbreviations & city-removal check
        assert_eq!(resolve_timezone("acst"), Some(Tz::Australia__Adelaide));
        assert_eq!(resolve_timezone("awst"), Some(Tz::Australia__Perth));
        assert_eq!(resolve_timezone("sast"), Some(Tz::Africa__Johannesburg));
        assert_eq!(resolve_timezone("gst"), Some(Tz::Asia__Dubai));
        assert_eq!(resolve_timezone("berlin"), None);
        assert_eq!(resolve_timezone("tokyo"), None);
        assert_eq!(resolve_timezone("new york"), None);
        assert_eq!(resolve_timezone("Firefox"), None);

        // Common aliases, multi-zone capitals, leading "the ", and territories
        assert_eq!(resolve_timezone("uk"), Some(Tz::Europe__London));
        assert_eq!(resolve_timezone("United Kingdom"), Some(Tz::Europe__London));
        assert_eq!(resolve_timezone("great britain"), Some(Tz::Europe__London));
        assert_eq!(resolve_timezone("usa"), Some(Tz::America__New_York));
        assert_eq!(resolve_timezone("America"), Some(Tz::America__New_York));
        assert_eq!(resolve_timezone("uae"), Some(Tz::Asia__Dubai));
        assert_eq!(resolve_timezone("South Korea"), Some(Tz::Asia__Seoul));
        assert_eq!(resolve_timezone("North Korea"), Some(Tz::Asia__Pyongyang));
        assert_eq!(resolve_timezone("Holland"), Some(Tz::Europe__Amsterdam));
        assert_eq!(resolve_timezone("the Netherlands"), Some(Tz::Europe__Amsterdam));
        assert_eq!(resolve_timezone("Czechia"), Some(Tz::Europe__Prague));
        assert_eq!(resolve_timezone("Czech Republic"), Some(Tz::Europe__Prague));
        assert_eq!(resolve_timezone("Turkiye"), Some(Tz::Europe__Istanbul));
        assert_eq!(resolve_timezone("Ivory Coast"), Some(Tz::Africa__Abidjan));
        assert_eq!(resolve_timezone("Cote d'Ivoire"), Some(Tz::Africa__Abidjan));
        assert_eq!(resolve_timezone("Burma"), Some(Tz::Asia__Yangon));
        assert_eq!(resolve_timezone("DRC"), Some(Tz::Africa__Kinshasa));
        assert_eq!(resolve_timezone("Russia"), Some(Tz::Europe__Moscow));
        assert_eq!(resolve_timezone("Indonesia"), Some(Tz::Asia__Jakarta));
        assert_eq!(resolve_timezone("Kazakhstan"), Some(Tz::Asia__Almaty));
        assert_eq!(resolve_timezone("Taiwan"), Some(Tz::Asia__Taipei));
        assert_eq!(resolve_timezone("Puerto Rico"), Some(Tz::America__Puerto_Rico));
        assert_eq!(resolve_timezone("Greenland"), Some(Tz::America__Nuuk));
        assert_eq!(resolve_timezone("Ukraine"), Some(Tz::Europe__Kyiv));
        assert_eq!(resolve_timezone("Vietnam"), Some(Tz::Asia__Ho_Chi_Minh));

        // Explicit source -> target across continents
        let cst_germany = evaluate("9 pm cst to germany")
            .expect("9 pm cst to germany should evaluate")
            .copy_value;
        assert!(
            (cst_germany.contains("CET") || cst_germany.contains("CEST"))
                && cst_germany.ends_with("(+1 day)"),
            "expected Berlin time with (+1 day), got: {cst_germany}"
        );

        let est_uk = evaluate("3pm est in uk")
            .expect("3pm est in uk should evaluate")
            .copy_value;
        assert!(
            est_uk.contains("GMT") || est_uk.contains("BST"),
            "expected UK time, got: {est_uk}"
        );

        // Word-boundary guard: `14:30 america` must not consume `am` from `america`.
        let am_guard = evaluate("14:30 america to uk")
            .expect("14:30 america to uk should evaluate")
            .copy_value;
        assert!(
            am_guard.contains("GMT") || am_guard.contains("BST"),
            "unexpected result for 14:30 america to uk: {am_guard}"
        );

        // Implicit local source -> target across every continent
        let local_brazil = evaluate("5 am to brazil")
            .expect("5 am to brazil should evaluate")
            .copy_value;
        assert!(local_brazil.contains("BRT"), "unexpected brazil: {local_brazil}");

        let local_thailand = evaluate("8 pm to thailand")
            .expect("8 pm to thailand should evaluate")
            .copy_value;
        assert!(
            local_thailand.contains("ICT") || local_thailand.contains("+07"),
            "unexpected thailand: {local_thailand}"
        );

        let local_nz = evaluate("3 pm to new zealand")
            .expect("3 pm to new zealand should evaluate")
            .copy_value;
        assert!(
            local_nz.contains("NZST") || local_nz.contains("NZDT"),
            "unexpected nz: {local_nz}"
        );

        let local_nl = evaluate("10 am to the netherlands")
            .expect("10 am to the netherlands should evaluate")
            .copy_value;
        assert!(
            local_nl.contains("CET") || local_nl.contains("CEST"),
            "unexpected nl: {local_nl}"
        );

        let local_za = evaluate("2 pm to south africa")
            .expect("2 pm to south africa should evaluate")
            .copy_value;
        assert!(local_za.contains("SAST"), "unexpected za: {local_za}");

        let local_sg = evaluate("8 PM to Singapore")
            .expect("8 PM to Singapore should evaluate")
            .copy_value;
        assert!(local_sg.contains("SGT"), "unexpected sg: {local_sg}");

        let local_jp = evaluate("18:00 to japan")
            .expect("18:00 to japan should evaluate")
            .copy_value;
        assert!(local_jp.contains("JST"), "unexpected jp: {local_jp}");

        // Current time lookups
        let egypt_now = evaluate("time in egypt")
            .expect("time in egypt should evaluate")
            .copy_value;
        assert!(
            egypt_now.ends_with("EET") || egypt_now.ends_with("EEST"),
            "unexpected time in egypt: {egypt_now}"
        );

        let japan_now = evaluate("now in japan")
            .expect("now in japan should evaluate")
            .copy_value;
        assert!(japan_now.ends_with("JST"), "unexpected now in japan: {japan_now}");

        let uk_now = evaluate("what time is it in the uk?")
            .expect("what time is it in the uk? should evaluate")
            .copy_value;
        assert!(
            uk_now.ends_with("GMT") || uk_now.ends_with("BST"),
            "unexpected uk time: {uk_now}"
        );

        assert!(evaluate("Firefox").is_none());
        assert!(evaluate("time in").is_none());
        assert!(evaluate("timeline").is_none());
    }

    #[test]
    fn evaluates_natural_language_math_and_percentage_queries() {
        // Casual framing + natural operators + thousands commas + currency
        assert_eq!(evaluate("50 times 4").unwrap().copy_value, "200");
        assert_eq!(evaluate("50 multiplied by 4").unwrap().copy_value, "200");
        assert_eq!(evaluate("50 multiply by 4").unwrap().copy_value, "200");
        assert_eq!(evaluate("5 x 4").unwrap().copy_value, "20");
        assert_eq!(evaluate("5x4").unwrap().copy_value, "20");
        assert_eq!(evaluate("1920x1080").unwrap().copy_value, "2073600");
        assert_eq!(evaluate("2 x 3 x 4").unwrap().copy_value, "24");
        assert_eq!(evaluate("2x3x4").unwrap().copy_value, "24");
        assert_eq!(evaluate("1,000 divided by 4").unwrap().copy_value, "250");
        assert_eq!(evaluate("100 divided by 4").unwrap().copy_value, "25");
        assert_eq!(evaluate("100 divide by 4").unwrap().copy_value, "25");
        assert_eq!(evaluate("100 over 4").unwrap().copy_value, "25");
        assert_eq!(evaluate("1,200 plus 300").unwrap().copy_value, "1500");
        assert_eq!(evaluate("1,250 plus 750").unwrap().copy_value, "2000");
        assert_eq!(evaluate("1,250 minus 250").unwrap().copy_value, "1000");
        assert_eq!(evaluate("what is 12 plus 8?").unwrap().copy_value, "20");
        assert_eq!(evaluate("what's 9 times 9?").unwrap().copy_value, "81");
        assert_eq!(evaluate("calculate 64 / 8 =").unwrap().copy_value, "8");

        // Powers & roots
        assert_eq!(evaluate("2 to the power of 10").unwrap().copy_value, "1024");
        assert_eq!(evaluate("9 squared").unwrap().copy_value, "81");
        assert_eq!(evaluate("3 cubed").unwrap().copy_value, "27");
        assert_eq!(evaluate("(2 + 3) squared").unwrap().copy_value, "25");
        assert_eq!(evaluate("square root of 144").unwrap().copy_value, "12");
        assert_eq!(evaluate("sqrt of 81").unwrap().copy_value, "9");
        assert_eq!(
            evaluate("what is the square root of 16?").unwrap().copy_value,
            "4"
        );

        // Human percentage math & leading `$`
        assert_eq!(evaluate("20% of 150").unwrap().copy_value, "30");
        assert_eq!(evaluate("20% of $1,500").unwrap().copy_value, "300");
        assert_eq!(evaluate("150 + 20%").unwrap().copy_value, "180");
        assert_eq!(evaluate("150 - 20%").unwrap().copy_value, "120");
        assert_eq!(evaluate("$1,200 + 15%").unwrap().copy_value, "1380");
        assert_eq!(evaluate("$1,200 - 15%").unwrap().copy_value, "1020");
        assert_eq!(evaluate("calculate 150 plus 20% =").unwrap().copy_value, "180");
        assert_eq!(evaluate("100 + 20% of 50").unwrap().copy_value, "110");
    }

    #[test]
    fn evaluates_spelled_out_units_with_in_and_into_connectors() {
        assert_eq!(
            evaluate("what is 75 fahrenheit in celsius?")
                .unwrap()
                .copy_value,
            "23.89 °C"
        );
        assert_eq!(
            evaluate("convert 100 celsius into kelvin").unwrap().copy_value,
            "373.15 K"
        );
        assert_eq!(evaluate("10 miles into km").unwrap().copy_value, "16.09 km");
        assert_eq!(evaluate("12 inches to feet").unwrap().copy_value, "1 ft");
        assert_eq!(evaluate("3 yards in meters").unwrap().copy_value, "2.74 m");
        assert_eq!(
            evaluate("2.5 kilometers to centimeters").unwrap().copy_value,
            "250000 cm"
        );
        assert_eq!(evaluate("180 pounds to kg").unwrap().copy_value, "81.65 kg");
        assert_eq!(evaluate("180 lbs into kilograms").unwrap().copy_value, "81.65 kg");
        assert_eq!(evaluate("16 ounces in pounds").unwrap().copy_value, "1 lb");
        assert_eq!(evaluate("1,000 grams to kg").unwrap().copy_value, "1 kg");
        assert_eq!(
            evaluate("2 gigabytes in megabytes").unwrap().copy_value,
            "2048 MB"
        );
        assert_eq!(
            evaluate("1 terabyte into gigabytes").unwrap().copy_value,
            "1024 GB"
        );
        assert_eq!(
            evaluate("4 megabytes to kilobytes").unwrap().copy_value,
            "4096 KB"
        );
    }

    #[test]
    fn ignores_non_math_queries_and_bare_numbers() {
        assert!(evaluate("").is_none());
        assert!(evaluate("notepad").is_none());
        assert!(evaluate("Notepad++").is_none());
        assert!(evaluate("Firefox").is_none());
        assert!(evaluate("Overwatch").is_none());
        assert!(evaluate("Overwatch 2").is_none());
        assert!(evaluate("Xbox").is_none());
        assert!(evaluate("DirectX 12").is_none());
        assert!(evaluate("7-Zip").is_none());
        assert!(evaluate("visual studio code").is_none());
        assert!(evaluate("what is firefox?").is_none());
        assert!(evaluate("convert video").is_none());
        assert!(evaluate("pi").is_none());
        assert!(evaluate("e").is_none());
        assert!(evaluate("sin(pi)").is_none());
        assert!(evaluate("42").is_none());
        assert!(evaluate("1,250").is_none());
        assert!(evaluate("$1,200").is_none());
        assert!(evaluate("what is 42?").is_none());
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

        // Passive LauncherModule::query pipeline end-to-end checks
        assert_eq!(calc_mod.query("50 times 4", false)[0].action_id, "200");
        assert_eq!(calc_mod.query("5 x 4", false)[0].action_id, "20");
        assert_eq!(calc_mod.query("5x4", false)[0].action_id, "20");
        assert_eq!(calc_mod.query("100 divided by 4", false)[0].action_id, "25");
        assert_eq!(calc_mod.query("1,200 plus 300", false)[0].action_id, "1500");
        assert_eq!(calc_mod.query("20% of 150", false)[0].action_id, "30");
        assert!(calc_mod.query("Firefox", false).is_empty());
        assert!(calc_mod.query("Xbox", false).is_empty());
    }
}
