/// Half-even rounding to an integer, represented as a float. As in Python's
/// integer result, zero carries no negative sign.
pub fn round_half_even(x: f64) -> f64 {
    let rounded = x.round_ties_even();
    if rounded == 0.0 { 0.0 } else { rounded }
}

/// Half-even rounding for sample indices within the range of i64.
pub fn round_half_even_i64(x: f64) -> i64 {
    py_int(round_half_even(x))
}

/// Truncate toward zero. The fixed-width result saturates outside i64 and
/// maps NaN to zero, following Rust's float-to-integer conversion.
pub fn py_int(x: f64) -> i64 {
    x as i64
}

/// Round the exact binary value to a decimal quantum and convert back to f64.
/// If the rounded magnitude exceeds f64, returns the corresponding infinity.
pub fn round_ndigits(x: f64, n: i32) -> f64 {
    if !x.is_finite() || x == 0.0 || n > 323 {
        return x;
    }
    if n < -308 {
        return 0.0_f64.copysign(x);
    }
    if n >= 0 {
        // Fixed precision rounds the exact binary input to nearest, ties to
        // even. Parsing rounds the decimal result back to binary.
        let places = n as usize;
        return format!("{x:.places$}").parse().expect("formatted float");
    }

    // At a quantum of ten or more, the midpoint is always an integer.
    // Split the exact integer part at that quantum and use the fractional
    // part only to distinguish a tie from a value just above it.
    let places = (-n) as usize;
    let magnitude = x.abs();
    let integer = magnitude.trunc();
    let mut digits = format!("{integer:.0}").into_bytes();
    if places > digits.len() {
        return 0.0_f64.copysign(x);
    }
    let split = digits.len() - places;
    let (kept, discarded) = digits.split_at(split);
    let odd = kept.last().is_some_and(|digit| (digit - b'0') % 2 == 1);
    let round_up = discarded[0] > b'5'
        || (discarded[0] == b'5'
            && (odd || magnitude != integer || discarded[1..].iter().any(|&digit| digit != b'0')));
    digits.truncate(split);
    if round_up {
        let carry_at = digits.iter().rposition(|&digit| digit != b'9');
        if let Some(index) = carry_at {
            digits[index] += 1;
            digits[index + 1..].fill(b'0');
        } else {
            digits.fill(b'0');
            digits.insert(0, b'1');
        }
    }
    if digits.is_empty() {
        return 0.0_f64.copysign(x);
    }
    let digits = std::str::from_utf8(&digits).expect("ASCII decimal digits");
    let rounded: f64 = format!("{digits}e{places}")
        .parse()
        .expect("formatted decimal");
    rounded.copysign(x)
}

pub fn float_repr(x: f64) -> String {
    if x.is_nan() {
        return "nan".into();
    }
    if x.is_infinite() {
        return if x.is_sign_negative() { "-inf" } else { "inf" }.into();
    }

    let magnitude = x.abs();
    let shortest = format!("{magnitude:e}");
    let (short_mantissa, _) = shortest.split_once('e').expect("scientific notation");
    let precision = short_mantissa
        .split_once('.')
        .map_or(0, |(_, tail)| tail.len());
    // Keep the shortest digit count. Explicit precision selects an even last
    // digit when two equally close shortest representations are available.
    let nearest = format!("{magnitude:.precision$e}");
    // At powers of two, float spacing can differ on either side. The
    // nearest decimal can fall outside the short side of that interval.
    let decimal = if nearest.parse::<f64>().expect("formatted float") == magnitude {
        &nearest
    } else {
        &shortest
    };
    let (mantissa, exponent) = decimal.split_once('e').expect("scientific notation");
    let exponent: i32 = exponent.parse().expect("decimal exponent");
    let mut output = String::new();
    if x.is_sign_negative() {
        output.push('-');
    }
    if !(-4..16).contains(&exponent) {
        let mantissa = if mantissa.contains('.') {
            mantissa.trim_end_matches('0').trim_end_matches('.')
        } else {
            mantissa
        };
        output.push_str(mantissa);
        output.push_str(&format!("e{exponent:+03}"));
        return output;
    }

    let digits = mantissa.replace('.', "");
    let digits = if magnitude == 0.0 {
        "0"
    } else {
        digits.trim_end_matches('0')
    };
    if exponent < 0 {
        output.push_str("0.");
        output.extend(std::iter::repeat_n('0', (-exponent - 1) as usize));
        output.push_str(digits);
    } else {
        let point = exponent as usize + 1;
        if point >= digits.len() {
            output.push_str(digits);
            output.extend(std::iter::repeat_n('0', point - digits.len()));
            output.push_str(".0");
        } else {
            output.push_str(&digits[..point]);
            output.push('.');
            output.push_str(&digits[point..]);
        }
    }
    output
}
