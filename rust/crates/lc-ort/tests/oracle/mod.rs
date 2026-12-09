use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

pub struct Oracle {
    pub root: PathBuf,
    pub dll: PathBuf,
    pub models: PathBuf,
}

impl Oracle {
    pub fn from_env() -> Self {
        let path = |name: &str| {
            PathBuf::from(std::env::var_os(name).unwrap_or_else(|| panic!("set {name}")))
        };
        assert_eq!(std::env::var("LC_REAL_MODELS").as_deref(), Ok("1"));
        Self {
            root: path("LC_ORACLE_DIR"),
            dll: path("LC_ORT_DLL"),
            models: path("LC_MODELS").join("endpoint"),
        }
    }

    pub fn runs(&self) -> impl Iterator<Item = Run> + '_ {
        [
            ("C1", &["auto", "zh"][..]),
            ("C2", &["auto", "ja"][..]),
            ("C3", &["auto", "en"][..]),
            ("C4", &["zh"][..]),
        ]
        .into_iter()
        .flat_map(move |(case, languages)| {
            languages.iter().flat_map(move |&language| {
                ["M1", "M3"]
                    .into_iter()
                    .map(move |mode| self.run(case, mode, language))
            })
        })
    }

    fn run(&self, case: &str, mode: &str, language: &str) -> Run {
        let name = format!("{case}__{mode}__{language}");
        let path = self.root.join("runs/cpu").join(format!("{name}.jsonl"));
        let text =
            fs::read_to_string(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display()));
        let rows: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let meta = &rows[0];
        assert_eq!(meta["kind"], "meta");
        assert_eq!(meta["case"], case);
        assert_eq!(meta["mode"], mode);
        assert_eq!(meta["language"], language);
        assert_eq!(meta["device"], "cpu");
        assert_eq!(meta["packet_samples"], 1600);
        assert_eq!(rows.last().unwrap()["kind"], "end");
        assert_eq!(rows.last().unwrap()["ok"], true);

        let count = index(meta, "input_samples");
        let silence = index(meta, "appended_silence_samples");
        let sidecar = path.with_extension("f32");
        let mut pcm = if sidecar.is_file() {
            read_f32(&sidecar)
        } else {
            let source = meta["input"].as_str().unwrap();
            read_f32(&self.root.join("decode").join(format!("{source}.f32")))
        };
        if pcm.len() == count {
            pcm.resize(count + silence, 0.0);
        }
        assert_eq!(pcm.len(), count + silence, "{name}");
        assert!(pcm[count..].iter().all(|value| value.to_bits() == 0));
        Run { name, pcm, rows }
    }
}

pub struct Run {
    pub name: String,
    pub pcm: Vec<f32>,
    pub rows: Vec<Value>,
}

impl Run {
    pub fn records<'a>(&'a self, kind: &'a str) -> impl Iterator<Item = &'a Value> {
        self.rows.iter().filter(move |row| row["kind"] == kind)
    }
}

pub fn index(record: &Value, key: &str) -> usize {
    record[key].as_u64().unwrap().try_into().unwrap()
}

pub fn read_f32(path: &Path) -> Vec<f32> {
    let bytes = fs::read(path).unwrap_or_else(|err| panic!("{}: {err}", path.display()));
    let (words, remainder) = bytes.as_chunks::<4>();
    assert!(remainder.is_empty(), "{}", path.display());
    words.iter().copied().map(f32::from_le_bytes).collect()
}
