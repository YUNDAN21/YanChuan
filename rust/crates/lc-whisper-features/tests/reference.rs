use std::fs;
use std::path::Path;

use lc_whisper_features::WhisperEndpointFeatures;

#[test]
fn official_and_python_whisper_features() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/fixtures/smart_turn");
    let extractor = WhisperEndpointFeatures::new(128_000);
    assert_eq!(extractor.shape(), [1, 80, 800]);
    for length in [5000, 128_000, 160_000] {
        let read = |name: &str| -> Vec<f32> {
            let bytes = fs::read(root.join(format!("{length}.{name}.f32"))).unwrap();
            let (words, remainder) = bytes.as_chunks::<4>();
            assert!(remainder.is_empty());
            words.iter().copied().map(f32::from_le_bytes).collect()
        };
        let input = read("input");
        assert_eq!(input.len(), length);
        let actual = extractor.extract(&input).unwrap();
        assert_eq!(actual.len(), 80 * 800);
        for reference in ["official", "python"] {
            let expected = read(reference);
            assert_eq!(expected.len(), actual.len());
            let mut maximum = 0.0_f64;
            let mut identical = 0;
            for (&actual, expected) in actual.iter().zip(expected) {
                assert!(actual.is_finite() && expected.is_finite());
                maximum = maximum.max((f64::from(actual) - f64::from(expected)).abs());
                identical += usize::from(actual.to_bits() == expected.to_bits());
            }
            println!(
                "{length} samples, {reference}: max_abs={maximum:.16e}, bits={identical}/{}",
                actual.len()
            );
            assert!(maximum <= 1e-5, "{reference}, {length}: {maximum}");
        }
    }
}

#[test]
fn context_controls_shape_and_uses_the_latest_validated_pcm() {
    let extractor = WhisperEndpointFeatures::new(320);
    assert_eq!(extractor.context_samples(), 320);
    assert_eq!(extractor.shape(), [1, 80, 2]);
    assert_eq!(extractor.extract(&[0.0]).unwrap(), vec![-1.5; 160]);
    let mut pcm = vec![0.5; 319];
    pcm.push(-0.5);
    let expected = extractor.extract(&pcm).unwrap();
    pcm.insert(0, 0.9);
    assert_eq!(extractor.extract(&pcm).unwrap(), expected);
    pcm[0] = f32::INFINITY;
    assert_eq!(extractor.extract(&pcm).unwrap_err().code, "invalid_audio");
}
