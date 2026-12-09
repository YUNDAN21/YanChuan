use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use lc_asr_audio_file::{AudioDecoder, AudioSource};
use lc_asr_core::AsrError;

// These readers consume the fixed, flat fields of the oracle's decode records.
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

fn string(record: &str, key: &str) -> String {
    quoted(field(record, key)).to_owned()
}

fn quoted(value: &str) -> &str {
    value
        .trim_start()
        .strip_prefix('"')
        .unwrap()
        .split_once('"')
        .unwrap()
        .0
}

fn number<T: std::str::FromStr>(record: &str, key: &str) -> T
where
    T::Err: std::fmt::Debug,
{
    field(record, key)
        .split([',', '}'])
        .next()
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

fn encoding(path: &Path) -> (&'static str, u16) {
    let mut file = File::open(path).unwrap();
    let mut header = [0; 12];
    file.read_exact(&mut header).unwrap();
    if &header[..4] == b"fLaC" {
        file.rewind().unwrap();
        let reader = claxon::FlacReader::new_ext(
            file,
            claxon::FlacReaderOptions {
                metadata_only: true,
                read_vorbis_comment: false,
            },
        )
        .unwrap();
        return ("FLAC PCM", reader.streaminfo().bits_per_sample as u16);
    }
    assert!(matches!(&header[..4], b"RIFF" | b"RF64"));
    loop {
        let mut chunk = [0; 8];
        file.read_exact(&mut chunk).unwrap();
        let length = u32::from_le_bytes(chunk[4..].try_into().unwrap());
        if &chunk[..4] == b"fmt " {
            let mut format = vec![0; length as usize];
            file.read_exact(&mut format).unwrap();
            let tag = u16::from_le_bytes(format[..2].try_into().unwrap());
            let tag = if tag == 0xfffe {
                u16::from_le_bytes(format[24..26].try_into().unwrap())
            } else {
                tag
            };
            return (
                match tag {
                    1 => "WAV PCM",
                    3 => "WAV float",
                    _ => panic!("unexpected WAV tag: {tag}"),
                },
                u16::from_le_bytes(format[14..16].try_into().unwrap()),
            );
        }
        file.seek(SeekFrom::Current(i64::from(length) + i64::from(length % 2)))
            .unwrap();
    }
}

fn ordered_bits(sample: f32) -> u32 {
    let bits = sample.to_bits();
    let sign = 0x8000_0000;
    if bits & sign == 0 {
        sign + bits
    } else {
        sign - (bits & !sign)
    }
}

#[derive(Default)]
struct Stats {
    files: usize,
    chunks: usize,
    samples: usize,
    equal: usize,
    max_abs: f64,
    max_ulp: u32,
}

impl Stats {
    fn add(&mut self, actual: f32, expected: f32) {
        assert!(actual.is_finite() && expected.is_finite());
        self.samples += 1;
        self.equal += usize::from(actual.to_bits() == expected.to_bits());
        self.max_abs = self
            .max_abs
            .max((f64::from(actual) - f64::from(expected)).abs());
        self.max_ulp = self
            .max_ulp
            .max(ordered_bits(actual).abs_diff(ordered_bits(expected)));
    }

    fn merge(&mut self, other: &Self) {
        self.files += other.files;
        self.chunks += other.chunks;
        self.samples += other.samples;
        self.equal += other.equal;
        self.max_abs = self.max_abs.max(other.max_abs);
        self.max_ulp = self.max_ulp.max(other.max_ulp);
    }
}

#[test]
#[ignore = "requires LC_ORACLE_DIR and the public LC_SAMPLES files"]
fn oracle_chunks_and_decoded_pcm() {
    let oracle = PathBuf::from(
        std::env::var_os("LC_ORACLE_DIR").expect("set LC_ORACLE_DIR to work/rust/oracle"),
    );
    let samples = PathBuf::from(
        std::env::var_os("LC_SAMPLES").expect("set LC_SAMPLES to the public sample directory"),
    );
    let synthetic = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata");
    let decode = oracle.join("decode");
    let index = fs::read_to_string(decode.join("index.json")).unwrap();
    let decoder = AudioDecoder::default();
    let mut stats = BTreeMap::<_, Stats>::new();
    let mut failures = Vec::new();
    let mut expected_errors = 0;
    let mut fleurs = 0;
    for input in index.split("\"input\":").skip(1).map(quoted) {
        let source = if input.starts_with("synthetic/") {
            synthetic.join(input)
        } else {
            samples.join(input)
        };
        let record = fs::read_to_string(decode.join(format!("{input}.chunks.json"))).unwrap();
        assert_eq!(string(&record, "input"), input);
        let mut chunks = decoder.chunks(AudioSource::Path(&source), 20.0);
        if field(&record, "ok").starts_with("false") {
            let expected_error = AsrError::new(
                string(&record, "error_code"),
                string(&record, "error_message"),
            );
            assert_eq!(
                chunks.next().unwrap().unwrap_err(),
                expected_error,
                "{input}"
            );
            assert!(chunks.next().is_none(), "{input}");
            assert_eq!(number::<usize>(&record, "samples"), 0, "{input}");
            assert!(field(&record, "chunks").starts_with("[]"), "{input}");
            expected_errors += 1;
            continue;
        }
        fleurs += usize::from(input.starts_with("fleurs/"));
        let expected = fs::read(decode.join(string(&record, "pcm"))).unwrap();
        let (expected, remainder) = expected.as_chunks::<4>();
        assert!(remainder.is_empty());
        assert_eq!(
            expected.len(),
            number::<usize>(&record, "samples"),
            "{input}"
        );
        let mut expected = expected.iter().copied().map(f32::from_le_bytes);
        let mut file = Stats {
            files: 1,
            ..Stats::default()
        };
        for record in field(&record, "chunks").split('{').skip(1) {
            let record = record.split_once('}').unwrap().0;
            let chunk = chunks.next().expect(input).unwrap();
            assert_eq!(file.chunks, number::<usize>(record, "index"), "{input}");
            assert_eq!(
                chunk.start.to_bits(),
                number::<f64>(record, "start").to_bits(),
                "{input}"
            );
            assert_eq!(
                chunk.end.to_bits(),
                number::<f64>(record, "end").to_bits(),
                "{input}"
            );
            assert_eq!(chunk.boundary, string(record, "boundary"), "{input}");
            assert_eq!(
                chunk.audio.samples().len(),
                number::<usize>(record, "samples"),
                "{input}"
            );
            for &sample in chunk.audio.samples() {
                file.add(sample, expected.next().expect(input));
            }
            file.chunks += 1;
        }
        assert!(chunks.next().is_none(), "extra chunk in {input}");
        assert_eq!(expected.len(), 0, "extra expected PCM in {input}");

        let kind = encoding(&source);
        let exact = matches!(kind, ("WAV PCM" | "FLAC PCM", 16) | ("WAV float", 32));
        if (exact && file.equal != file.samples) || file.max_ulp > 1 {
            failures.push(input);
        }
        if file.max_ulp > 0 {
            println!(
                "{input}: max_abs={:.16e}, max_ulp={}, bits={}/{}",
                file.max_abs, file.max_ulp, file.equal, file.samples
            );
        }
        stats.entry(kind).or_default().merge(&file);
    }
    assert_eq!(fleurs, 165);
    assert_eq!(expected_errors, 1);
    assert_eq!(stats.values().map(|stat| stat.files).sum::<usize>(), 178);
    for ((encoding, bits), stat) in stats {
        println!(
            "{encoding} {bits}: files={}, chunks={}, max_abs={:.16e}, max_ulp={}, bits={}/{}",
            stat.files, stat.chunks, stat.max_abs, stat.max_ulp, stat.equal, stat.samples
        );
    }
    assert!(
        failures.is_empty(),
        "PCM comparison failed for {failures:?}"
    );
}
