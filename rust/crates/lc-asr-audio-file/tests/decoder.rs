use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use lc_asr_audio_file::{AudioDecoder, AudioSource};
use lc_asr_core::{AsrError, FileDecoder};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/synthetic")
        .join(name)
}

fn chunk(output: &mut Vec<u8>, name: &[u8; 4], data: &[u8]) {
    output.extend(name);
    output.extend((data.len() as u32).to_le_bytes());
    output.extend(data);
    if !data.len().is_multiple_of(2) {
        output.push(0);
    }
}

fn wav(rate: u32, channels: u16, code: u16, bits: u16, samples: &[u8], rf64: bool) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend(if rf64 { b"RF64" } else { b"RIFF" });
    bytes.extend([0; 4]);
    bytes.extend(b"WAVE");
    if rf64 {
        let mut lengths = vec![0; 28];
        lengths[8..16].copy_from_slice(&(samples.len() as u64).to_le_bytes());
        chunk(&mut bytes, b"ds64", &lengths);
    }
    chunk(&mut bytes, b"JUNK", &[0, 1, 2]);
    let mut format = Vec::new();
    let align = channels * (bits / 8);
    format.extend(code.to_le_bytes());
    format.extend(channels.to_le_bytes());
    format.extend(rate.to_le_bytes());
    format.extend((rate * u32::from(align)).to_le_bytes());
    format.extend(align.to_le_bytes());
    format.extend(bits.to_le_bytes());
    chunk(&mut bytes, b"fmt ", &format);
    let data_header = bytes.len();
    chunk(&mut bytes, b"data", samples);
    let riff_size = (bytes.len() - 8) as u32;
    if rf64 {
        bytes[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        bytes[20..28].copy_from_slice(&u64::from(riff_size).to_le_bytes());
        bytes[36..44].copy_from_slice(&(samples.len() as u64 / u64::from(align)).to_le_bytes());
        bytes[data_header + 4..data_header + 8].copy_from_slice(&u32::MAX.to_le_bytes());
    } else {
        bytes[4..8].copy_from_slice(&riff_size.to_le_bytes());
    }
    bytes
}

fn pcm16(samples: impl IntoIterator<Item = i16>) -> Vec<u8> {
    samples.into_iter().flat_map(i16::to_le_bytes).collect()
}

#[test]
fn test_chunk_decoder_resamples_stereo_and_flac() {
    let stereo = pcm16((0..24_000).flat_map(|frame| {
        let angle = f64::from(frame) * std::f64::consts::TAU / 48_000.0;
        [
            (8192.0 * (440.0 * angle).sin()) as i16,
            (8192.0 * (660.0 * angle).sin()) as i16,
        ]
    }));
    let mut source = Cursor::new(wav(48_000, 2, 1, 16, &stereo, false));
    let decoder: &dyn FileDecoder = &AudioDecoder::default();
    let chunks = decoder
        .chunks(AudioSource::Reader(&mut source), 20.0)
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].audio.sample_rate(), 16_000);
    assert_eq!(chunks[0].audio.samples().len(), 8000);
    assert!(!chunks[0].audio.is_silent());
    let path = fixture("tone.flac.fixture");
    let chunks = decoder
        .chunks(AudioSource::Path(&path), 20.0)
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].audio.samples().len(), 16_000);
    assert!(!chunks[0].audio.is_silent());

    // Restart at the next PCM frame even when it falls inside one FLAC block.
    let chunks = decoder
        .chunks(AudioSource::Path(&path), 0.5)
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].end, 0.5);
    assert_eq!(chunks[1].start, 0.5);
    assert_eq!(chunks[1].end, 1.0);
    assert!(
        chunks
            .iter()
            .all(|chunk| chunk.audio.samples().len() == 8000)
    );
}

#[test]
fn test_long_file_uses_bounded_windows_and_preserves_timeline() {
    struct TrackedReader {
        file: Cursor<Vec<u8>>,
        bytes_read: usize,
    }
    impl Read for TrackedReader {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let amount = self.file.read(buffer)?;
            self.bytes_read += amount;
            Ok(amount)
        }
    }
    impl Seek for TrackedReader {
        fn seek(&mut self, target: SeekFrom) -> io::Result<u64> {
            self.file.seek(target)
        }
    }
    let one_second: Vec<_> = (0..16_000)
        .map(|index| {
            (3276.8 * (f64::from(index) * std::f64::consts::TAU * 440.0 / 16_000.0).sin()) as i16
        })
        .collect();
    let samples = pcm16(one_second.iter().copied().cycle().take(145 * 16_000));
    let mut source = TrackedReader {
        file: Cursor::new(wav(16_000, 1, 1, 16, &samples, false)),
        bytes_read: 0,
    };
    let decoder = AudioDecoder::default();
    let mut iterator = decoder.chunks(AudioSource::Reader(&mut source), 20.0);
    let first = iterator.next().unwrap().unwrap();
    assert_eq!((first.start, first.end), (0.0, 20.0));
    drop(iterator);
    assert!(source.bytes_read >= 2 * 20 * 16_000 && source.bytes_read < 2 * 20 * 16_000 + 128);

    let chunks = decoder
        .chunks(AudioSource::Reader(&mut source), 20.0)
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(chunks.len(), 8);
    assert_eq!(chunks[0].start, 0.0);
    assert_eq!(chunks.last().unwrap().end, 145.0);
    assert_eq!(chunks.last().unwrap().boundary, "end");
    assert!(
        chunks
            .windows(2)
            .all(|p| p[0].end == p[1].start && p[0].boundary == "max_duration")
    );
    assert!(
        chunks
            .iter()
            .all(|chunk| chunk.audio.duration_seconds() <= 20.1)
    );
}

fn first_error(decoder: &AudioDecoder, payload: Vec<u8>, seconds: f64) -> AsrError {
    let mut source = Cursor::new(payload);
    let mut chunks = decoder.chunks(AudioSource::Reader(&mut source), seconds);
    let error = chunks.next().unwrap().unwrap_err();
    assert!(chunks.next().is_none());
    drop(chunks);
    assert!(source.position() <= source.get_ref().len() as u64);
    error
}

#[test]
fn test_invalid_file_contract_before_model_loading() {
    let decoder = AudioDecoder::default();
    for (payload, code, message) in [
        (vec![], "empty_audio", "音频文件为空。"),
        (
            b"invalid".to_vec(),
            "invalid_audio",
            "无法解码音频，请提供有效的 WAV 或 FLAC。",
        ),
        (
            wav(16_000, 1, 1, 16, &[0; 640], false),
            "audio_too_short",
            "音频至少需要 0.1 秒。",
        ),
        (
            wav(7999, 1, 1, 16, &[0; 3200], false),
            "invalid_audio",
            "采样率或声道数量不受支持。",
        ),
        (
            wav(16_000, 9, 1, 16, &[0; 18], false),
            "invalid_audio",
            "采样率或声道数量不受支持。",
        ),
        (
            wav(
                16_000,
                1,
                3,
                32,
                &f32::NAN.to_le_bytes().repeat(1600),
                false,
            ),
            "invalid_audio",
            "音频包含非有限数值。",
        ),
    ] {
        assert_eq!(
            first_error(&decoder, payload, 20.0),
            AsrError::new(code, message)
        );
    }
    for seconds in [0.0999, f64::NAN, f64::INFINITY] {
        assert_eq!(
            first_error(&decoder, vec![], seconds),
            AsrError::new("invalid_options", "文件识别窗口至少需要 0.1 秒。")
        );
    }
}

#[test]
fn test_file_limits_silent_input_and_local_path() {
    let payload = wav(16_000, 1, 1, 16, &[0; 32_000], false);
    for (decoder, expected) in [
        (
            AudioDecoder::new(Some(10), None),
            AsrError::new("upload_too_large", "音频文件超过上传大小限制。"),
        ),
        (
            AudioDecoder::new(None, Some(0.5)),
            AsrError::new("audio_too_long", "音频时长超过配置上限。"),
        ),
    ] {
        assert_eq!(first_error(&decoder, payload.clone(), 20.0), expected);
    }
    let decoder = AudioDecoder::new(Some(payload.len() as u64), Some(1.0));
    let mut source = Cursor::new(payload);
    let chunk = decoder
        .chunks(AudioSource::Reader(&mut source), 20.0)
        .next()
        .unwrap()
        .unwrap();
    assert!(chunk.audio.is_silent());
    let path = fixture("silence-3s.wav.fixture");
    let decoder = AudioDecoder::default();
    let chunk = decoder
        .chunks(AudioSource::Path(&path), 20.0)
        .next()
        .unwrap()
        .unwrap();
    assert!(chunk.audio.is_silent());
    assert_eq!(chunk.audio.duration_seconds(), 3.0);
}

#[test]
fn wav_pcm_float_wavex_and_rf64_sample_values() {
    let decoder = AudioDecoder::default();
    for (code, bits, bytes, expected) in [
        (1, 8, vec![0, 128, 255], [-1.0, 0.0, 127.0 / 128.0]),
        (
            1,
            16,
            pcm16([i16::MIN, 0, i16::MAX]),
            [-1.0, 0.0, 32767.0 / 32768.0],
        ),
        (
            1,
            24,
            vec![0, 0, 128, 0, 0, 0, 255, 255, 127],
            [-1.0, 0.0, 8_388_607.0 / 8_388_608.0],
        ),
        (
            1,
            32,
            [i32::MIN, 0, i32::MAX]
                .into_iter()
                .flat_map(i32::to_le_bytes)
                .collect(),
            [-1.0, 0.0, 1.0],
        ),
        (
            3,
            32,
            [-1.5_f32, -0.0, 0.25]
                .into_iter()
                .flat_map(f32::to_le_bytes)
                .collect(),
            [-1.5, 0.0, 0.25],
        ),
        (
            3,
            64,
            [-1.5_f64, -0.0, 0.25]
                .into_iter()
                .flat_map(f64::to_le_bytes)
                .collect(),
            [-1.5, 0.0, 0.25],
        ),
    ] {
        for rf64 in [false, true] {
            let mut source = Cursor::new(wav(16_000, 1, code, bits, &bytes.repeat(600), rf64));
            let chunk = decoder
                .chunks(AudioSource::Reader(&mut source), 20.0)
                .next()
                .unwrap()
                .unwrap();
            assert_eq!(chunk.audio.samples().len(), 1800);
            for (index, sample) in chunk.audio.samples().iter().enumerate() {
                assert_eq!(
                    sample.to_bits(),
                    (expected[index % 3] as f32).to_bits(),
                    "code={code}, bits={bits}, RF64={rf64}"
                );
            }
        }
    }
    let path = fixture("wavex.wav.fixture");
    let chunk = decoder
        .chunks(AudioSource::Path(&path), 20.0)
        .next()
        .unwrap()
        .unwrap();
    assert_eq!(chunk.audio.samples().len(), 16_000);
    assert!(!chunk.audio.is_silent());
}

#[test]
fn prefers_latest_quiet_frame_and_merges_short_tail() {
    let decoder = AudioDecoder::default();
    let samples = pcm16((0..64_800).map(|index| {
        if (25_600..27_200).contains(&index) || (28_800..30_400).contains(&index) {
            0
        } else {
            8192
        }
    }));
    let mut source = Cursor::new(wav(16_000, 1, 1, 16, &samples, false));
    let chunks = decoder
        .chunks(AudioSource::Reader(&mut source), 2.0)
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(chunks.len(), 3);
    assert_eq!(
        (chunks[0].start, chunks[0].end, chunks[0].boundary.as_str()),
        (0.0, 1.9, "pause")
    );
    assert_eq!(
        (chunks[1].start, chunks[1].end, chunks[1].boundary.as_str()),
        (1.9, 3.9, "max_duration")
    );
    assert_eq!(
        (chunks[2].start, chunks[2].end, chunks[2].boundary.as_str()),
        (3.9, 4.05, "end")
    );

    let mut source = Cursor::new(wav(16_000, 1, 1, 16, &samples[..2 * 32_800], false));
    let chunks = decoder
        .chunks(AudioSource::Reader(&mut source), 2.0)
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(chunks.len(), 1);
    assert_eq!((chunks[0].end, chunks[0].boundary.as_str()), (2.05, "end"));
}

#[test]
fn reports_unsupported_audio_for_valid_aiff() {
    let mut source = b"FORM\x00\x00\x0c\xaeAIFFCOMM\x00\x00\x00\x12\x00\x01\x00\x00\x06\x40\x00\x10\x40\x0c\xfa\x00\x00\x00\x00\x00\x00\x00SSND\x00\x00\x0c\x88".to_vec();
    source.extend([0; 3208]);
    assert_eq!(
        first_error(&AudioDecoder::default(), source, 20.0),
        AsrError::new("unsupported_audio", "目前支持 WAV 和 FLAC。")
    );
}
