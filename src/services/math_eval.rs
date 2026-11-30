use bigdecimal::num_traits::{Signed, ToPrimitive, Zero};
use bigdecimal::{BigDecimal, RoundingMode};
use std::num::NonZeroU64;
use std::str::FromStr;

const MAX_EXPRESSION_LENGTH: usize = 1000;
const MAX_RECURSION_DEPTH: usize = 64;
const MAX_FACTORIAL: i32 = 100;
const ARITHMETIC_PRECISION: u64 = 34; // IEEE 754 DECIMAL128
const TRANSCENDENTAL_PRECISION: u64 = 15;

#[derive(Debug, Clone)]
pub struct EvaluationResult {
    pub value: BigDecimal,
    pub formatted: String,
}

fn round_arithmetic(val: BigDecimal) -> BigDecimal {
    val.with_precision_round(
        NonZeroU64::new(ARITHMETIC_PRECISION).unwrap(),
        RoundingMode::HalfEven,
    )
}

fn divide_arithmetic(left: &BigDecimal, right: &BigDecimal) -> BigDecimal {
    round_arithmetic(left / right)
}

pub fn evaluate(expression: &str) -> Result<EvaluationResult, String> {
    let trimmed = expression.trim();
    if trimmed.is_empty() {
        return Err("Expression cannot be empty".to_string());
    }
    if trimmed.chars().count() > MAX_EXPRESSION_LENGTH {
        return Err(format!(
            "Expression exceeds maximum length of {MAX_EXPRESSION_LENGTH} characters"
        ));
    }

    let mut parser = Parser::new(trimmed);
    let value = parser.parse()?;
    let formatted = format_decimal(&value);
    Ok(EvaluationResult { value, formatted })
}

pub fn format_decimal(value: &BigDecimal) -> String {
    if value.is_zero() {
        return "0".to_string();
    }
    let normalized = value.normalized();
    let (_, scale) = normalized.as_bigint_and_exponent();
    let digits = normalized.digits() as i64;
    if scale <= 0 && (digits - scale) <= 20 {
        return normalized.to_plain_string();
    }
    let as_f64 = normalized.to_f64().unwrap_or(f64::INFINITY);
    let abs = as_f64.abs();
    if (1e-6..1e15).contains(&abs) {
        return normalized.to_plain_string();
    }
    normalized.to_scientific_notation()
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
    depth: usize,
}

impl Parser {
    fn new(input: &str) -> Self {
        Self {
            chars: input.chars().collect(),
            pos: 0,
            depth: 0,
        }
    }

    fn parse(&mut self) -> Result<BigDecimal, String> {
        let result = self.parse_add_sub()?;
        self.skip_whitespace();
        if self.pos < self.chars.len() {
            return Err(format!(
                "Unexpected character '{}' at position {}",
                self.chars[self.pos], self.pos
            ));
        }
        Ok(result)
    }

    fn parse_add_sub(&mut self) -> Result<BigDecimal, String> {
        let mut left = self.parse_mul_div_mod()?;
        loop {
            self.skip_whitespace();
            if self.consume('+') {
                let right = self.parse_mul_div_mod()?;
                left = round_arithmetic(left + right);
            } else if self.consume('-') {
                let right = self.parse_mul_div_mod()?;
                left = round_arithmetic(left - right);
            } else {
                return Ok(left);
            }
        }
    }

    fn parse_mul_div_mod(&mut self) -> Result<BigDecimal, String> {
        let mut left = self.parse_unary()?;
        loop {
            self.skip_whitespace();
            if self.consume('*') {
                let right = self.parse_unary()?;
                left = round_arithmetic(left * right);
            } else if self.consume('/') {
                let right = self.parse_unary()?;
                if right.is_zero() {
                    return Err("Division by zero".to_string());
                }
                left = divide_arithmetic(&left, &right);
            } else if self.consume('%') {
                let right = self.parse_unary()?;
                if right.is_zero() {
                    return Err("Modulo by zero".to_string());
                }
                left = decimal_remainder(&left, &right)?;
            } else {
                return Ok(left);
            }
        }
    }

    fn parse_unary(&mut self) -> Result<BigDecimal, String> {
        self.skip_whitespace();
        if self.consume('+') {
            return self.parse_unary();
        }
        if self.consume('-') {
            return Ok(-self.parse_unary()?);
        }
        self.parse_power()
    }

    fn parse_power(&mut self) -> Result<BigDecimal, String> {
        let base = self.parse_primary()?;
        self.skip_whitespace();
        if self.consume('^') {
            let exponent = self.parse_unary()?;
            return decimal_pow(&base, &exponent);
        }
        Ok(base)
    }

    fn parse_primary(&mut self) -> Result<BigDecimal, String> {
        self.skip_whitespace();
        if self.pos >= self.chars.len() {
            return Err("Unexpected end of expression".to_string());
        }

        if self.consume('(') {
            self.enter_depth()?;
            let res = (|| {
                let value = self.parse_add_sub()?;
                self.skip_whitespace();
                if !self.consume(')') {
                    return Err(format!(
                        "Missing closing parenthesis ')' at position {}",
                        self.pos
                    ));
                }
                Ok(value)
            })();
            self.depth -= 1;
            return res;
        }

        let ch = self.chars[self.pos];
        if ch.is_ascii_digit() || ch == '.' {
            return self.parse_number();
        }

        if ch.is_alphabetic() || ch == '_' {
            let ident = self.parse_identifier();
            self.skip_whitespace();
            if self.consume('(') {
                self.enter_depth()?;
                let res = (|| {
                    let args = self.parse_arguments()?;
                    evaluate_function(&ident, &args)
                })();
                self.depth -= 1;
                return res;
            }
            return evaluate_constant(&ident);
        }

        Err(format!("Unexpected character '{}' at position {}", ch, self.pos))
    }

    fn parse_arguments(&mut self) -> Result<Vec<BigDecimal>, String> {
        let mut args = Vec::new();
        self.skip_whitespace();
        if self.consume(')') {
            return Ok(args);
        }
        loop {
            args.push(self.parse_add_sub()?);
            self.skip_whitespace();
            if self.consume(',') {
                continue;
            }
            if self.consume(')') {
                return Ok(args);
            }
            return Err(format!("Expected ',' or ')' at position {}", self.pos));
        }
    }

    fn parse_number(&mut self) -> Result<BigDecimal, String> {
        let start = self.pos;
        let mut has_digits = false;
        let mut has_dot = false;

        while self.pos < self.chars.len() {
            let c = self.chars[self.pos];
            if c.is_ascii_digit() {
                has_digits = true;
                self.pos += 1;
            } else if c == '.' && !has_dot {
                has_dot = true;
                self.pos += 1;
            } else {
                break;
            }
        }

        if !has_digits {
            return Err(format!("Invalid number at position {start}"));
        }

        if self.pos < self.chars.len()
            && (self.chars[self.pos] == 'e' || self.chars[self.pos] == 'E')
        {
            let exp_start = self.pos;
            self.pos += 1;
            if self.pos < self.chars.len()
                && (self.chars[self.pos] == '+' || self.chars[self.pos] == '-')
            {
                self.pos += 1;
            }
            let mut exp_digits = 0;
            while self.pos < self.chars.len() && self.chars[self.pos].is_ascii_digit() {
                exp_digits += 1;
                self.pos += 1;
            }
            if exp_digits == 0 {
                self.pos = exp_start;
            }
        }

        let token: String = self.chars[start..self.pos].iter().collect();
        BigDecimal::from_str(&token).map_err(|_| format!("Invalid number: {token}"))
    }

    fn parse_identifier(&mut self) -> String {
        let start = self.pos;
        while self.pos < self.chars.len() {
            let c = self.chars[self.pos];
            if c.is_alphanumeric() || c == '_' {
                self.pos += 1;
            } else {
                break;
            }
        }
        self.chars[start..self.pos]
            .iter()
            .collect::<String>()
            .to_lowercase()
    }

    fn enter_depth(&mut self) -> Result<(), String> {
        self.depth += 1;
        if self.depth > MAX_RECURSION_DEPTH {
            return Err(format!(
                "Expression nesting exceeds maximum depth of {MAX_RECURSION_DEPTH}"
            ));
        }
        Ok(())
    }

    fn skip_whitespace(&mut self) {
        while self.pos < self.chars.len() && self.chars[self.pos].is_whitespace() {
            self.pos += 1;
        }
    }

    fn consume(&mut self, expected: char) -> bool {
        if self.pos < self.chars.len() && self.chars[self.pos] == expected {
            self.pos += 1;
            true
        } else {
            false
        }
    }
}

fn evaluate_constant(name: &str) -> Result<BigDecimal, String> {
    match name {
        "pi" => BigDecimal::from_str(&format!("{}", std::f64::consts::PI))
            .map_err(|e| e.to_string()),
        "e" => BigDecimal::from_str(&format!("{}", std::f64::consts::E))
            .map_err(|e| e.to_string()),
        "tau" => BigDecimal::from_str(&format!("{}", std::f64::consts::TAU))
            .map_err(|e| e.to_string()),
        _ => Err(format!("Unknown identifier: {name}")),
    }
}

fn evaluate_function(name: &str, args: &[BigDecimal]) -> Result<BigDecimal, String> {
    match name {
        "abs" => {
            require_arity(name, args, 1)?;
            Ok(args[0].abs())
        }
        "neg" => {
            require_arity(name, args, 1)?;
            Ok(-args[0].clone())
        }
        "sign" => {
            require_arity(name, args, 1)?;
            let s = if args[0].is_zero() {
                0
            } else if args[0].is_positive() {
                1
            } else {
                -1
            };
            Ok(BigDecimal::from(s))
        }
        "floor" => {
            require_arity(name, args, 1)?;
            Ok(args[0].with_scale_round(0, RoundingMode::Floor))
        }
        "ceil" => {
            require_arity(name, args, 1)?;
            Ok(args[0].with_scale_round(0, RoundingMode::Ceiling))
        }
        "round" => {
            if args.len() == 1 {
                Ok(args[0].with_scale_round(0, RoundingMode::HalfUp))
            } else if args.len() == 2 {
                let scale = to_int_exact(&args[1], "round scale")?;
                if !(-20..=20).contains(&scale) {
                    return Err("round scale must be between -20 and 20".to_string());
                }
                Ok(args[0].with_scale_round(scale as i64, RoundingMode::HalfUp))
            } else {
                Err("Function 'round' expects 1 or 2 arguments".to_string())
            }
        }
        "sqrt" => {
            require_arity(name, args, 1)?;
            let v = to_f64(&args[0]);
            if v < 0.0 {
                return Err("Square root of negative number".to_string());
            }
            from_double(v.sqrt(), "sqrt")
        }
        "cbrt" => {
            require_arity(name, args, 1)?;
            from_double(to_f64(&args[0]).cbrt(), "cbrt")
        }
        "sin" => {
            require_arity(name, args, 1)?;
            from_double(to_f64(&args[0]).sin(), "sin")
        }
        "cos" => {
            require_arity(name, args, 1)?;
            from_double(to_f64(&args[0]).cos(), "cos")
        }
        "tan" => {
            require_arity(name, args, 1)?;
            from_double(to_f64(&args[0]).tan(), "tan")
        }
        "asin" => {
            require_arity(name, args, 1)?;
            let v = to_f64(&args[0]);
            if !(-1.0..=1.0).contains(&v) {
                return Err("asin argument must be in [-1, 1]".to_string());
            }
            from_double(v.asin(), "asin")
        }
        "acos" => {
            require_arity(name, args, 1)?;
            let v = to_f64(&args[0]);
            if !(-1.0..=1.0).contains(&v) {
                return Err("acos argument must be in [-1, 1]".to_string());
            }
            from_double(v.acos(), "acos")
        }
        "atan" => {
            require_arity(name, args, 1)?;
            from_double(to_f64(&args[0]).atan(), "atan")
        }
        "atan2" => {
            require_arity(name, args, 2)?;
            from_double(to_f64(&args[0]).atan2(to_f64(&args[1])), "atan2")
        }
        "sinh" => {
            require_arity(name, args, 1)?;
            from_double(to_f64(&args[0]).sinh(), "sinh")
        }
        "cosh" => {
            require_arity(name, args, 1)?;
            from_double(to_f64(&args[0]).cosh(), "cosh")
        }
        "tanh" => {
            require_arity(name, args, 1)?;
            from_double(to_f64(&args[0]).tanh(), "tanh")
        }
        "ln" => {
            require_arity(name, args, 1)?;
            let v = to_f64(&args[0]);
            if v <= 0.0 {
                return Err("ln argument must be positive".to_string());
            }
            from_double(v.ln(), "ln")
        }
        "log" | "log10" => {
            require_arity(name, args, 1)?;
            let v = to_f64(&args[0]);
            if v <= 0.0 {
                return Err(format!("{name} argument must be positive"));
            }
            from_double(v.log10(), name)
        }
        "log2" => {
            require_arity(name, args, 1)?;
            let v = to_f64(&args[0]);
            if v <= 0.0 {
                return Err("log2 argument must be positive".to_string());
            }
            from_double(v.log2(), "log2")
        }
        "exp" => {
            require_arity(name, args, 1)?;
            from_double(to_f64(&args[0]).exp(), "exp")
        }
        "deg" => {
            require_arity(name, args, 1)?;
            from_double(to_f64(&args[0]).to_degrees(), "deg")
        }
        "rad" => {
            require_arity(name, args, 1)?;
            from_double(to_f64(&args[0]).to_radians(), "rad")
        }
        "pow" => {
            require_arity(name, args, 2)?;
            decimal_pow(&args[0], &args[1])
        }
        "mod" => {
            require_arity(name, args, 2)?;
            if args[1].is_zero() {
                return Err("Modulo by zero".to_string());
            }
            decimal_remainder(&args[0], &args[1])
        }
        "min" => {
            require_min_arity(name, args)?;
            let mut min = args[0].clone();
            for arg in &args[1..] {
                if arg < &min {
                    min = arg.clone();
                }
            }
            Ok(min)
        }
        "max" => {
            require_min_arity(name, args)?;
            let mut max = args[0].clone();
            for arg in &args[1..] {
                if arg > &max {
                    max = arg.clone();
                }
            }
            Ok(max)
        }
        "sum" => {
            require_min_arity(name, args)?;
            let mut sum = BigDecimal::zero();
            for arg in args {
                sum = round_arithmetic(sum + arg);
            }
            Ok(sum)
        }
        "avg" | "mean" => {
            require_min_arity(name, args)?;
            let mut sum = BigDecimal::zero();
            for arg in args {
                sum = round_arithmetic(sum + arg);
            }
            let count = BigDecimal::from(args.len() as u64);
            Ok(divide_arithmetic(&sum, &count))
        }
        "factorial" | "fact" => {
            require_arity(name, args, 1)?;
            let n = to_int_exact(&args[0], "factorial")?;
            if !(0..=MAX_FACTORIAL).contains(&n) {
                return Err(format!(
                    "factorial argument must be between 0 and {MAX_FACTORIAL}"
                ));
            }
            let mut fact = BigDecimal::from(1);
            for i in 2..=n {
                fact *= BigDecimal::from(i);
            }
            Ok(fact)
        }
        _ => Err(format!("Unknown function: {name}")),
    }
}

fn decimal_remainder(left: &BigDecimal, right: &BigDecimal) -> Result<BigDecimal, String> {
    if right.is_zero() {
        return Err("Modulo by zero".to_string());
    }
    let quotient = divide_arithmetic(left, right)
        .with_scale_round(0, RoundingMode::Down);
    Ok(round_arithmetic(left - &(quotient * right)))
}

fn decimal_pow(base: &BigDecimal, exponent: &BigDecimal) -> Result<BigDecimal, String> {
    if is_integral(exponent)
        && let Ok(int_exp) = to_int_exact(exponent, "exponent")
            && (-1000..=1000).contains(&int_exp) {
                if base.is_zero() && int_exp < 0 {
                    return Err("Zero cannot be raised to a negative power".to_string());
                }
                let abs_exp = int_exp.unsigned_abs();
                let mut result = BigDecimal::from(1);
                let mut factor = base.clone();
                let mut e = abs_exp;
                while e > 0 {
                    if e & 1 == 1 {
                        result = round_arithmetic(result * &factor);
                    }
                    e >>= 1;
                    if e > 0 {
                        factor = round_arithmetic(&factor * &factor);
                    }
                }
                if int_exp < 0 {
                    return Ok(divide_arithmetic(&BigDecimal::from(1), &result));
                }
                return Ok(result);
            }

    let b = to_f64(base);
    let e = to_f64(exponent);
    if b < 0.0 && !is_integral(exponent) {
        return Err("Negative base with non-integer exponent".to_string());
    }
    if b == 0.0 && e < 0.0 {
        return Err("Zero cannot be raised to a negative power".to_string());
    }
    from_double(b.powf(e), "power")
}

fn is_integral(value: &BigDecimal) -> bool {
    let stripped = value.normalized();
    let (_, scale) = stripped.as_bigint_and_exponent();
    scale <= 0
}

fn to_int_exact(value: &BigDecimal, context: &str) -> Result<i32, String> {
    let stripped = value.normalized();
    let (_, scale) = stripped.as_bigint_and_exponent();
    if scale > 0 {
        return Err(format!("{context} must be an integer"));
    }
    stripped
        .to_i32()
        .ok_or_else(|| format!("{context} must be an integer"))
}

fn to_f64(value: &BigDecimal) -> f64 {
    value.to_f64().unwrap_or(f64::NAN)
}

fn from_double(value: f64, context: &str) -> Result<BigDecimal, String> {
    if value.is_nan() || value.is_infinite() {
        return Err(format!("Result of {context} is undefined or overflows"));
    }
    if value == 0.0 {
        return Ok(BigDecimal::zero());
    }
    let dec = BigDecimal::from_str(&format!("{value}"))
        .map_err(|_| format!("Result of {context} is undefined or overflows"))?;
    Ok(dec.with_precision_round(
        NonZeroU64::new(TRANSCENDENTAL_PRECISION).unwrap(),
        RoundingMode::HalfUp,
    ))
}

fn require_arity(name: &str, args: &[BigDecimal], expected: usize) -> Result<(), String> {
    if args.len() != expected {
        return Err(format!(
            "Function '{name}' expects {expected} argument(s), got {}",
            args.len()
        ));
    }
    Ok(())
}

fn require_min_arity(name: &str, args: &[BigDecimal]) -> Result<(), String> {
    if args.is_empty() {
        return Err(format!("Function '{name}' expects at least 1 argument(s)"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_exact_decimal_arithmetic() {
        assert_eq!(evaluate("0.1 + 0.2").unwrap().formatted, "0.3");
        assert_eq!(evaluate("(1250 * 0.18) / 3").unwrap().formatted, "75");
        assert_eq!(evaluate("10 % 3").unwrap().formatted, "1");
        assert_eq!(evaluate("1.5e2 + 50").unwrap().formatted, "200");
    }

    #[test]
    fn respects_precedence_and_associativity() {
        assert_eq!(evaluate("2 + 3 * 4").unwrap().formatted, "14");
        assert_eq!(evaluate("(2 + 3) * 4").unwrap().formatted, "20");
        assert_eq!(evaluate("2 ^ 3 ^ 2").unwrap().formatted, "512");
        assert_eq!(evaluate("-2 ^ 2").unwrap().formatted, "-4");
        assert_eq!(evaluate("(-2) ^ 2").unwrap().formatted, "4");
        assert_eq!(evaluate("2 ^ -2").unwrap().formatted, "0.25");
    }

    #[test]
    fn evaluates_constants_and_functions() {
        assert_eq!(evaluate("sqrt(16) + cbrt(27)").unwrap().formatted, "7");
        assert_eq!(evaluate("round(sqrt(2) ^ 2, 10)").unwrap().formatted, "2");
        assert_eq!(evaluate("avg(10, 20, 30, 40)").unwrap().formatted, "25");
        assert_eq!(evaluate("sum(1.1, 2.2, 3.3)").unwrap().formatted, "6.6");
        assert_eq!(
            evaluate("min(9, -3, 4) + max(9, -3, 4)").unwrap().formatted,
            "6"
        );
        assert_eq!(evaluate("factorial(5)").unwrap().formatted, "120");
        assert_eq!(evaluate("log10(1000) + log2(8)").unwrap().formatted, "6");
        assert_eq!(evaluate("round(ln(e), 4)").unwrap().formatted, "1");
        assert_eq!(evaluate("round(cos(pi), 6)").unwrap().formatted, "-1");
        assert_eq!(evaluate("round(deg(pi / 2), 4)").unwrap().formatted, "90");
    }

    #[test]
    fn rejects_invalid_and_domain_errors() {
        assert!(evaluate("   ").is_err());
        assert!(evaluate("10 / 0").unwrap_err().contains("Division by zero"));
        assert!(evaluate("sqrt(-1)").is_err());
        assert!(evaluate("ln(0)").is_err());
        assert!(evaluate("unknownFunc(5)").is_err());
        assert!(evaluate("(1 + 2").is_err());
    }
}
