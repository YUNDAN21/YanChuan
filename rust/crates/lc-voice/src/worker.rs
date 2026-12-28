//! One model process per session. Binary transport is private to the backend.
use std::{
    io::{self, Read, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
};
#[derive(Clone, Default)]
pub struct Stop(Arc<Mutex<(bool, Option<Child>)>>);
impl Stop {
    pub fn cancel(&self) {
        let mut s = self.0.lock().unwrap();
        s.0 = true;
        if let Some(c) = &mut s.1 {
            let _ = c.kill();
        }
    }
    pub fn stopped(&self) -> bool {
        self.0.lock().unwrap().0
    }
}
pub struct Worker {
    stop: Stop,
    input: std::process::ChildStdin,
    output: std::process::ChildStdout,
}
fn bad() -> io::Error {
    io::Error::other("无法使用声纹识别模型")
}
impl Worker {
    pub fn open(exe: &Path, root: &Path, stop: Stop) -> io::Result<Self> {
        let mut cmd = Command::new(exe);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        let mut state = stop.0.lock().unwrap();
        if state.0 || state.1.is_some() {
            return Err(bad());
        }
        let mut c = cmd
            .arg(root)
            .arg("--progress")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let input = c.stdin.take().unwrap();
        let output = c.stdout.take().unwrap();
        state.1 = Some(c);
        drop(state);
        Ok(Self {
            stop,
            input,
            output,
        })
    }
    fn send(&mut self, pcm: &[f32], whole: bool) -> io::Result<()> {
        if !(400..=345_600_000).contains(&pcm.len()) || pcm.iter().any(|x| !x.is_finite()) {
            return Err(bad());
        }
        self.input
            .write_all(&((pcm.len() as u32) | ((whole as u32) << 31)).to_le_bytes())?;
        let mut buf = [0u8; 16384];
        for block in pcm.chunks(4096) {
            for (v, b) in block.iter().zip(buf.chunks_exact_mut(4)) {
                b.copy_from_slice(&v.to_le_bytes());
            }
            self.input.write_all(&buf[..block.len() * 4])?;
        }
        self.input.flush()
    }
    pub fn vector(&mut self, pcm: &[f32]) -> io::Result<Vec<f32>> {
        self.try_vector(pcm)?.ok_or_else(bad)
    }
    /// The private protocol reserves a complete zero frame for an unusable clip.
    /// A short frame, in contrast, means the pipe can no longer be trusted.
    pub fn try_vector(&mut self, pcm: &[f32]) -> io::Result<Option<Vec<f32>>> {
        self.send(pcm, false)?;
        read_vector(&mut self.output)
    }
    pub fn segments(&mut self, pcm: &[f32]) -> io::Result<Vec<(f64, f64)>> {
        self.segments_with_progress(pcm, &mut |_, _| {})
    }
    pub fn segments_with_progress(
        &mut self,
        pcm: &[f32],
        progress: &mut dyn FnMut(u32, u32),
    ) -> io::Result<Vec<(f64, f64)>> {
        self.send(pcm, true)?;
        let n = segment_count(&mut self.output, progress)?;
        let mut b = [0; 4];
        let mut list = Vec::new();
        for _ in 0..n {
            self.output.read_exact(&mut b)?;
            let a = f32::from_le_bytes(b) as f64;
            self.output.read_exact(&mut b)?;
            let z = f32::from_le_bytes(b) as f64;
            if !(a >= 0. && z > a && z <= pcm.len() as f64 / 16000. + 0.1) {
                return Err(bad());
            }
            list.push((a, z.min(pcm.len() as f64 / 16000.)));
        }
        Ok(list)
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        if let Some(mut c) = self.stop.0.lock().unwrap().1.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

// Legacy workers send just the final count. A progress packet starts with
// u32::MAX, which cannot be a valid segment count, followed by two u32s.
fn segment_count(reader: &mut impl Read, progress: &mut dyn FnMut(u32, u32)) -> io::Result<u32> {
    let mut word = || {
        let mut b = [0; 4];
        reader.read_exact(&mut b)?;
        Ok::<_, io::Error>(u32::from_le_bytes(b))
    };
    loop {
        match word()? {
            count @ 0..=100_000 => return Ok(count),
            u32::MAX => {
                let (current, total) = (word()?, word()?);
                if total == 0 || current > total {
                    return Err(bad());
                }
                progress(current, total);
            }
            _ => return Err(bad()),
        }
    }
}

fn read_vector(output: &mut impl Read) -> io::Result<Option<Vec<f32>>> {
    let mut buf = [0; 768];
    output.read_exact(&mut buf)?;
    let mut v: Vec<_> = buf
        .chunks_exact(4)
        .map(|s| f32::from_le_bytes(s.try_into().unwrap()))
        .collect();
    Ok(super::normalize(&mut v).then_some(v))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn progress_is_optional_and_precedes_the_segment_count() {
        let words = [u32::MAX, 1, 2, u32::MAX, 2, 2, 7, 0];
        let bytes = words.into_iter().flat_map(u32::to_le_bytes).collect::<Vec<_>>();
        let mut input = bytes.as_slice();
        let mut updates = Vec::new();
        let n = segment_count(&mut input, &mut |i, n| updates.push((i, n))).unwrap();
        assert_eq!(n, 7);
        assert_eq!(updates, [(1, 2), (2, 2)]);
        assert_eq!(segment_count(&mut input, &mut |_, _| panic!()).unwrap(), 0);
        for words in [vec![u32::MAX, 2, 1], vec![u32::MAX, 1], vec![100_001], vec![u32::MAX, 0, 0]] {
            let bytes = words.into_iter().flat_map(u32::to_le_bytes).collect::<Vec<_>>();
            assert!(segment_count(&mut bytes.as_slice(), &mut |_, _| panic!()).is_err());
        }
    }
    #[test]
    fn unusable_frame_does_not_consume_the_next_response() {
        let mut bytes = vec![0u8; 3 * 768 + 12];
        bytes[768..772].copy_from_slice(&f32::NAN.to_le_bytes());
        bytes[1536..1540].copy_from_slice(&3f32.to_le_bytes());
        let mut input = bytes.as_slice();
        assert_eq!(read_vector(&mut input).unwrap(), None);
        assert_eq!(read_vector(&mut input).unwrap(), None);
        assert_eq!(read_vector(&mut input).unwrap().unwrap()[0], 1.);
        assert_eq!(
            read_vector(&mut input).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }
}
