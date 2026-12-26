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
        name: "Inline Calculator",
        description: "Evaluate math expressions, percentages, bases, and unit conversions live in search.",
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

/// Evaluates a passive search query when it clearly signals calculation intent.
pub fn evaluate(query: &str) -> Option<CalcResult> {
    let trimmed = query.trim();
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
    evaluate_with_fend(trimmed, false)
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
        assert!(r7.copy_value.contains("miles"));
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
