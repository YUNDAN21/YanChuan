//! Local, user-bound voiceprint snapshots. A removal invalidates the undo slot.
use super::*;
use lc_voice::{Bank, MODEL};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
fn failed() -> ServiceError {
    ServiceError::request_failed("无法读取或保存本机声纹库，请检查账户、目录和模型版本。")
}
#[cfg(windows)]
fn protect(data: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    #[repr(C)]
    struct Blob {
        len: u32,
        data: *mut u8,
    }
    #[link(name = "crypt32")]
    unsafe extern "system" {
        fn CryptProtectData(
            input: &Blob,
            description: *const u16,
            entropy: *const Blob,
            reserved: *const u8,
            prompt: *const u8,
            flags: u32,
            out: &mut Blob,
        ) -> i32;
        fn CryptUnprotectData(
            input: &Blob,
            description: *mut *mut u16,
            entropy: *const Blob,
            reserved: *const u8,
            prompt: *const u8,
            flags: u32,
            out: &mut Blob,
        ) -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LocalFree(ptr: *mut u8) -> *mut u8;
    }
    use std::ptr::{null, null_mut};
    let input = Blob {
        len: data.len().try_into().map_err(|_| failed())?,
        data: data.as_ptr().cast_mut(),
    };
    let mut out = Blob {
        len: 0,
        data: null_mut(),
    };
    // SAFETY: input stays alive throughout the call. DPAPI owns the output until LocalFree.
    unsafe {
        let ok = if encrypt {
            CryptProtectData(&input, null(), null(), null(), null(), 1, &mut out)
        } else {
            CryptUnprotectData(&input, null_mut(), null(), null(), null(), 1, &mut out)
        };
        if ok == 0 || out.data.is_null() {
            return Err(failed());
        }
        let result = std::slice::from_raw_parts(out.data, out.len as usize).to_vec();
        LocalFree(out.data);
        Ok(result)
    }
}
#[cfg(not(windows))]
fn protect(_: &[u8], _: bool) -> Result<Vec<u8>> {
    Err(failed())
}
#[derive(Default, Clone, Serialize, Deserialize)]
pub(super) struct Vault {
    #[serde(skip)]
    pub rev: i64,
    #[serde(skip)]
    pub undoable: bool,
    pub enabled: bool,
    pub models: Option<PathBuf>,
    pub bank: Bank,
    // Keep the stable subject ID in the protected store, even after a rename.
    #[serde(default)]
    pub claims: BTreeMap<String, BTreeMap<i64, String>>,
    #[serde(default)]
    pub sources: BTreeMap<String, String>,
    // Distinguish support votes from the replaceable nominee in each meeting.
    #[serde(default)]
    pub votes: BTreeMap<String, BTreeSet<i64>>,
}
fn open(path: &Path) -> Result<Connection> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|_| failed())?;
    }
    let db = Connection::open(path).map_err(|_| failed())?;
    db.busy_timeout(Duration::from_secs(5))
        .map_err(|_| failed())?;
    db.execute_batch("PRAGMA secure_delete=ON;CREATE TABLE IF NOT EXISTS voice_bank(id INTEGER PRIMARY KEY CHECK(id=1),rev INTEGER NOT NULL,current BLOB,previous BLOB);INSERT OR IGNORE INTO voice_bank(id,rev) VALUES(1,0);").map_err(|_|failed())?;
    Ok(db)
}
impl Vault {
    pub fn revoke(&mut self, meeting: &str, entries: impl Iterator<Item = i64>) -> bool {
        if !self.bank.processed.contains(meeting) {
            return false;
        }
        let Some(by_id) = self.claims.get_mut(meeting) else {
            // Early snapshots have no evidence ledger. Prefer dropping this meeting's
            // votes to retaining an untraceable corrected claim.
            self.bank.retract(meeting);
            return true;
        };
        let people: BTreeSet<_> = entries.filter_map(|id| by_id.get(&id).cloned()).collect();
        if people.is_empty() {
            return false;
        }
        self.bank.retract_people(meeting, &people);
        by_id.retain(|_, k| !people.contains(k));
        if let Some(votes) = self.votes.get_mut(meeting) {
            votes.retain(|id| by_id.contains_key(id));
        }
        true
    }
    pub fn first_source(&mut self, id: &str, store: &MeetingStore) -> Result<bool> {
        let Some(source) = store.voice_file_source()? else {
            return Ok(true);
        };
        let key = FileInput::voice_source_id(&source)?;
        Ok(self.claim_source(key, id))
    }
    pub(super) fn claim_source(&mut self, key: String, id: &str) -> bool {
        // Prior versions appended the Windows ChangeTime, which changes on rename.
        let legacy = format!("{key}:");
        if self
            .sources
            .iter()
            .any(|(k, owner)| k.starts_with(&legacy) && owner != id)
        {
            return false;
        }
        self.sources.entry(key).or_insert_with(|| id.to_owned()) == id
    }
    pub fn revision(root: &Path) -> Result<i64> {
        let p = root.join("voiceprints.sqlite3");
        if !p.exists() {
            return Ok(0);
        }
        Connection::open_with_flags(p, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|_| failed())?
            .query_row("SELECT rev FROM voice_bank WHERE id=1", [], |r| r.get(0))
            .map_err(|_| failed())
    }
    pub fn load(root: &Path) -> Result<Self> {
        let p = root.join("voiceprints.sqlite3");
        if !p.exists() {
            return Ok(Self::default());
        }
        let (rev, data, undoable): (i64, Option<Vec<u8>>, bool) = open(&p)?
            .query_row(
                "SELECT rev,current,previous IS NOT NULL FROM voice_bank",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(|_| failed())?;
        let mut v = Self::default();
        if let Some(data) = data {
            let (model, value): (String, Self) =
                serde_json::from_slice(&protect(&data, false)?).map_err(|_| failed())?;
            if model != MODEL {
                return Err(failed());
            }
            v = value;
        }
        v.rev = rev;
        v.undoable = undoable;
        Ok(v)
    }
    pub(super) fn coupled_save(
        &self,
        db: &Connection,
        root: &Path,
        clear: bool,
    ) -> lc_meetings::Result<()> {
        self.coupled_update(db, root, clear, false)
    }
    pub(super) fn coupled_update(
        &self,
        db: &Connection,
        root: &Path,
        clear: bool,
        progress: bool,
    ) -> lc_meetings::Result<()> {
        let error = || {
            lc_meetings::MeetingError::request_failed("声纹库保存失败，会议中的姓名和已保存的声纹都没有改动。")
        };
        let raw = serde_json::to_vec(&(MODEL, self)).map_err(|_| error())?;
        let bytes = protect(&raw, true).map_err(|_| error())?;
        let path = root.join("voiceprints.sqlite3");
        if !path.exists() {
            drop(open(&path).map_err(|_| error())?);
        }
        db.execute(
            "ATTACH DATABASE ? AS companion",
            [path.to_str().ok_or_else(error)?],
        )
        .map_err(|_| error())?;
        db.execute_batch("PRAGMA companion.secure_delete=ON")
            .map_err(|_| error())?;
        let n = db.execute("UPDATE companion.voice_bank SET rev=rev+1,previous=CASE WHEN ? THEN NULL WHEN ? THEN previous ELSE current END,current=? WHERE rev=?",params![clear,progress,bytes,self.rev]).map_err(|_|error())?;
        if n != 1 {
            return Err(error());
        }
        Ok(())
    }
    pub fn save(&self, root: &Path, clear: bool) -> Result<()> {
        self.persist(root, clear, false)
    }
    #[cfg(test)]
    pub fn progress(&self, root: &Path) -> Result<()> {
        self.persist(root, false, true)
    }
    fn persist(&self, root: &Path, clear: bool, progress: bool) -> Result<()> {
        let raw = serde_json::to_vec(&(MODEL, self)).map_err(|_| failed())?;
        let bytes = protect(&raw, true)?;
        let changed=open(&root.join("voiceprints.sqlite3"))?.execute("UPDATE voice_bank SET rev=rev+1,previous=CASE WHEN ? THEN NULL WHEN ? THEN previous ELSE current END,current=? WHERE rev=?",params![clear,progress,bytes,self.rev]).map_err(|_|failed())?;
        if changed == 0 {
            return Err(ServiceError::request_failed("声纹库已更新，请重新打开后再试。"));
        }
        Ok(())
    }
    pub fn undo(&self, root: &Path) -> Result<()> {
        let db = open(&root.join("voiceprints.sqlite3"))?;
        let previous: Vec<u8> = db
            .query_row(
                "SELECT previous FROM voice_bank WHERE rev=? AND previous IS NOT NULL",
                [self.rev],
                |r| r.get(0),
            )
            .map_err(|_| ServiceError::request_failed("没有可撤销的声纹更新。"))?;
        let (model, mut restored): (String, Self) =
            serde_json::from_slice(&protect(&previous, false)?).map_err(|_| failed())?;
        if model != MODEL {
            return Err(failed());
        }
        restored
            .bank
            .processed
            .extend(self.bank.processed.iter().cloned());
        restored.bank.latest = restored.bank.latest.max(self.bank.latest.clone());
        restored.sources.extend(self.sources.clone());
        restored.rev = self.rev;
        restored.save(root, true)?;
        Ok(())
    }
}
