use std::fs;
use std::path::{Path, PathBuf};

use lc_asr_dsp::{
    hanning, kaiser, mean_f32, resample_poly, sinc, sum_f32, sum_f64, to_16k, var_f32,
};

fn fixtures(suite: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/fixtures")
        .join(suite)
}

fn read_f32(path: impl AsRef<Path>) -> Vec<f32> {
    let bytes = fs::read(path).unwrap();
    let (words, remainder) = bytes.as_chunks::<4>();
    assert!(remainder.is_empty());
    words.iter().copied().map(f32::from_le_bytes).collect()
}

fn read_f64(path: impl AsRef<Path>) -> Vec<f64> {
    let bytes = fs::read(path).unwrap();
    let (words, remainder) = bytes.as_chunks::<8>();
    assert!(remainder.is_empty());
    words.iter().copied().map(f64::from_le_bytes).collect()
}

// The oracle's numeric fixture manifests are flat records with unique keys.
fn field<'a>(record: &'a str, key: &str) -> &'a str {
    record
        .split_once(&format!("\"{key}\""))
        .unwrap()
        .1
        .split_once(':')
        .unwrap()
        .1
        .trim_start()
}

fn decimal(record: &str, key: &str) -> f64 {
    field(record, key)
        .split([',', '}'])
        .next()
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

fn cases(index: &str) -> impl Iterator<Item = &str> {
    field(index, "cases")
        .split('{')
        .skip(1)
        .map(|case| case.split_once('}').unwrap().0)
}

fn list<'a>(record: &'a str, key: &str) -> impl Iterator<Item = &'a str> {
    let after_open = field(record, key).strip_prefix('[').unwrap();
    after_open
        .split_once(']')
        .unwrap()
        .0
        .split(',')
        .map(str::trim)
}

#[derive(Default)]
struct Comparison {
    total: usize,
    identical: usize,
    max_error: f64,
}

impl Comparison {
    fn add(&mut self, actual: f64, expected: f64) {
        assert!(actual.is_finite() && expected.is_finite());
        self.total += 1;
        self.identical += usize::from(actual.to_bits() == expected.to_bits());
        self.max_error = self.max_error.max((actual - expected).abs());
    }

    fn check(&self, name: &str, tolerance: f64) {
        println!(
            "{name}: max_abs={:.16e}, bits={}/{}",
            self.max_error, self.identical, self.total
        );
        assert!(self.total > 0 && self.max_error <= tolerance, "{name}");
    }
}

#[test]
fn numpy_contiguous_reductions_match_by_bits() {
    let root = fixtures("numpy_reductions");
    let index = fs::read_to_string(root.join("index.json")).unwrap();
    let mut reductions = 0;
    let mut normalized_values = 0;
    for case in cases(&index) {
        let length = decimal(case, "length") as usize;
        let samples = read_f32(root.join(format!("{length}.input.f32")));
        assert_eq!(samples.len(), length);
        for (key, actual) in [
            ("sum_f32", sum_f32(&samples)),
            ("mean_f32", mean_f32(&samples)),
            ("var_f32", var_f32(&samples)),
        ] {
            assert_eq!(
                actual.to_bits(),
                (decimal(case, key) as f32).to_bits(),
                "{key}, n={length}"
            );
            reductions += 1;
        }
        let doubles: Vec<_> = samples.iter().copied().map(f64::from).collect();
        assert_eq!(
            sum_f64(&doubles).to_bits(),
            decimal(case, "sum_f64").to_bits(),
            "sum_f64, n={length}"
        );
        reductions += 1;

        if field(case, "normalized") == "true" {
            let mean = mean_f32(&samples);
            let scale = (var_f32(&samples) + 1e-7_f32).sqrt();
            let expected = read_f32(root.join(format!("{length}.normalized.f32")));
            assert_eq!(samples.len(), expected.len());
            for (index, (&sample, expected)) in samples.iter().zip(expected).enumerate() {
                assert_eq!(
                    ((sample - mean) / scale).to_bits(),
                    expected.to_bits(),
                    "n={length}, i={index}"
                );
                normalized_values += 1;
            }
        }
    }
    assert_eq!(reductions, 116);
    assert_eq!(normalized_values, 1305);
    for length in [0, 1, 7, 8, 128, 129, 8193] {
        assert_eq!(sum_f32(&vec![-0.0; length]).to_bits(), 0);
        assert_eq!(sum_f64(&vec![-0.0; length]).to_bits(), 0);
    }
    println!(
        "NumPy reductions: bits={reductions}/{reductions}; normalized: bits={normalized_values}/{normalized_values}"
    );
}

#[test]
fn test_matches_recorded_scipy_output() {
    let root = fixtures("resample");
    let index = fs::read_to_string(root.join("index.json")).unwrap();
    let mut scipy_comparison = Comparison::default();
    let mut numpy_comparison = Comparison::default();
    let mut rounded_comparison = Comparison::default();
    let mut count = 0;
    for case in cases(&index) {
        let name = field(case, "name")
            .trim_start_matches('"')
            .split_once('"')
            .unwrap()
            .0;
        let rate = decimal(case, "rate") as u32;
        let input = read_f32(root.join(format!("{name}.input.f32")));
        assert_eq!(input.len(), decimal(case, "length") as usize);
        let doubles: Vec<_> = input.iter().copied().map(f64::from).collect();
        let actual = resample_poly(
            &doubles,
            decimal(case, "up") as usize,
            decimal(case, "down") as usize,
        );
        let actual_rounded = to_16k(&input, rate);
        assert_eq!(actual.len(), decimal(case, "output_length") as usize);
        assert_eq!(actual_rounded.len(), actual.len());

        let expected = read_f64(root.join(format!("{name}.output.f64")));
        assert_eq!(actual.len(), expected.len(), "{name}");
        for ((&actual, &rounded), expected) in actual.iter().zip(&actual_rounded).zip(expected) {
            numpy_comparison.add(actual, expected);
            rounded_comparison.add(f64::from(rounded), f64::from(expected as f32));
        }

        let scipy = fs::read_to_string(root.join(format!("{name}.scipy.json"))).unwrap();
        let stride = decimal(&scipy, "stride") as usize;
        let expected: Vec<f64> = list(&scipy, "samples")
            .map(|value| value.parse().unwrap())
            .collect();
        assert_eq!(actual.len().div_ceil(stride), expected.len(), "{name}");
        for (&actual, expected) in actual.iter().step_by(stride).zip(expected) {
            scipy_comparison.add(actual, expected);
        }
        count += 1;
    }
    assert_eq!(count, 21);
    scipy_comparison.check("SciPy", 1e-9);
    numpy_comparison.check("NumPy resampling (f64)", 1e-12);
    rounded_comparison.check("NumPy resampling (f32)", 1e-7);
}

#[test]
fn test_float32_input_stays_float32_and_16k_is_unchanged() {
    let input: Vec<_> = (0..480)
        .map(|index| 2.0 * (index as f32 / 479.0) - 1.0)
        .collect();
    let reduced: Vec<f32> = to_16k(&input, 48000);
    assert_eq!(reduced.len(), 160);
    assert_eq!(to_16k(&input, 16000), input);
    assert_eq!(resample_poly(&input, 2, 2), input);
}

#[test]
fn test_tone_is_kept_and_alias_is_removed() {
    for rate in [44100, 48000] {
        let tone = |frequency: f64| {
            let input: Vec<_> = (0..rate)
                .map(|index| {
                    (2.0 * std::f64::consts::PI * frequency * (f64::from(index) / f64::from(rate)))
                        .sin()
                })
                .collect();
            let output = to_16k(&input, rate);
            let middle = &output[1000..15000];
            (middle.iter().map(|sample| sample * sample).sum::<f64>() / middle.len() as f64).sqrt()
        };
        assert!((tone(1000.0) - 0.5_f64.sqrt()).abs() < 0.01, "{rate}");
        assert!(tone(10000.0) < 0.01 * 0.5_f64.sqrt(), "{rate}");
    }
}

#[test]
fn windows_and_sinc_match_numpy() {
    let root = fixtures("windows");
    let index = fs::read_to_string(root.join("index.json")).unwrap();
    let compare = |identity: &str, actual: &[f64], expected: &[f64]| {
        assert_eq!(actual.len(), expected.len(), "{identity}");
        let mut comparison = Comparison::default();
        for (&a, &e) in actual.iter().zip(expected) {
            comparison.add(a, e);
        }
        comparison.check(identity, 1e-12);
    };
    let hann = decimal(&index, "hann") as usize;
    compare(
        "Hann",
        &hanning(hann),
        &read_f64(root.join(format!("hann-{hann}.f64"))),
    );
    let beta = decimal(&index, "kaiser_beta");
    for length in list(&index, "kaiser") {
        let actual = kaiser(length.parse().unwrap(), beta);
        compare(
            &format!("Kaiser {length}"),
            &actual,
            &read_f64(root.join(format!("kaiser-{length}.f64"))),
        );
    }
    let sinc_values: Vec<_> = read_f64(root.join("sinc.input.f64"))
        .into_iter()
        .map(sinc)
        .collect();
    compare(
        "sinc",
        &sinc_values,
        &read_f64(root.join("sinc.output.f64")),
    );
    assert_eq!(sinc(0.0).to_bits(), 1.0_f64.to_bits());
    assert_eq!(sinc(-0.0).to_bits(), 1.0_f64.to_bits());
    assert!(hanning(0).is_empty() && kaiser(0, 5.0).is_empty());
    assert_eq!(hanning(1), [1.0]);
    assert_eq!(kaiser(1, 5.0), [1.0]);
}
