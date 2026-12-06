//! Streams between commands: captured buffers, VFS file sinks, bounded pipes,
//! plus the per-call [`Budget`] (timeout / step limit / cancellation).

use jadebox_vfs::{Pool, Vfs, WriteMode};
use std::io::{self, Cursor, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Mutex};

// ---------------------------------------------------------------- budget

/// Why execution was stopped.
///
/// Timeouts and step limits are intentionally not implemented yet; only
/// external cancellation exists.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum Abort {
    Cancelled,
}

impl std::fmt::Display for Abort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Abort::Cancelled => write!(f, "cancelled"),
        }
    }
}

impl Abort {
    /// Exit status reported for an aborted call.
    pub fn status(&self) -> i32 {
        130
    }
}

/// Monotonic milliseconds since an arbitrary start (None where unavailable,
/// e.g. `wasm32-unknown-unknown`). Used for telemetry only.
pub fn monotonic_ms() -> Option<u64> {
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        None
    }
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        use std::sync::OnceLock;
        use std::time::Instant;
        static START: OnceLock<Instant> = OnceLock::new();
        Some(START.get_or_init(Instant::now).elapsed().as_millis() as u64)
    }
}

/// Per-call execution context: a cancellation flag plus a step counter
/// (commands and loop iterations), reported in telemetry.
#[derive(Debug)]
pub struct Budget {
    started_ms: Option<u64>,
    steps: AtomicU64,
    cancel: Arc<AtomicBool>,
}

impl Budget {
    pub fn new(cancel: Arc<AtomicBool>) -> Arc<Self> {
        Arc::new(Budget { started_ms: monotonic_ms(), steps: AtomicU64::new(0), cancel })
    }

    pub fn unlimited() -> Arc<Self> {
        Self::new(Arc::new(AtomicBool::new(false)))
    }

    /// Fails once the call has been cancelled.
    pub fn check(&self) -> Result<(), Abort> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(Abort::Cancelled);
        }
        Ok(())
    }

    /// Count one unit of work and check for cancellation.
    pub fn step(&self) -> Result<(), Abort> {
        self.steps.fetch_add(1, Ordering::Relaxed);
        self.check()
    }

    /// The shared cancellation flag (for runtimes that poll it, e.g. WebAssembly epochs).
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }

    pub fn steps(&self) -> u64 {
        self.steps.load(Ordering::Relaxed)
    }

    pub fn elapsed_ms(&self) -> u64 {
        match (self.started_ms, monotonic_ms()) {
            (Some(s), Some(n)) => n.saturating_sub(s),
            _ => 0,
        }
    }
}

fn interrupted(a: Abort) -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, a.to_string())
}

// ---------------------------------------------------------------- pipes

const PIPE_CHUNK: usize = 64 * 1024;
const PIPE_DEPTH: usize = 16;

pub struct PipeWriter {
    tx: SyncSender<Vec<u8>>,
}

pub struct PipeReader {
    rx: Receiver<Vec<u8>>,
    cur: Vec<u8>,
    pos: usize,
}

/// A bounded in-process pipe (at most ~1 MiB in flight).
pub fn pipe() -> (PipeWriter, PipeReader) {
    let (tx, rx) = sync_channel(PIPE_DEPTH);
    (PipeWriter { tx }, PipeReader { rx, cur: Vec::new(), pos: 0 })
}

impl Write for PipeWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let n = buf.len().min(PIPE_CHUNK);
        self.tx.send(buf[..n].to_vec()).map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "broken pipe"))?;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Read for PipeReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.pos >= self.cur.len() {
            match self.rx.recv() {
                Ok(chunk) => {
                    self.cur = chunk;
                    self.pos = 0;
                }
                Err(_) => return Ok(0),
            }
        }
        let n = buf.len().min(self.cur.len() - self.pos);
        buf[..n].copy_from_slice(&self.cur[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

// ---------------------------------------------------------------- input

pub enum Source {
    Null,
    Bytes(Cursor<Vec<u8>>),
    Pipe(PipeReader),
}

/// A shareable input stream.
#[derive(Clone)]
pub struct Input(Arc<Mutex<Source>>);

impl Input {
    pub fn null() -> Self {
        Input(Arc::new(Mutex::new(Source::Null)))
    }
    pub fn bytes(b: Vec<u8>) -> Self {
        Input(Arc::new(Mutex::new(Source::Bytes(Cursor::new(b)))))
    }
    pub fn pipe(r: PipeReader) -> Self {
        Input(Arc::new(Mutex::new(Source::Pipe(r))))
    }
}

impl Read for &Input {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut g = self.0.lock().unwrap();
        match &mut *g {
            Source::Null => Ok(0),
            Source::Bytes(c) => c.read(buf),
            Source::Pipe(p) => p.read(buf),
        }
    }
}

// ---------------------------------------------------------------- output

/// A growable capture buffer charged against a memory pool.
pub struct Capture {
    pub data: Vec<u8>,
    pub limit: usize,
    pub truncated: bool,
    pool: Option<Arc<Pool>>,
    charged: u64,
    /// If true, exceeding the limit is an error (pipes); otherwise output is truncated (tool results).
    strict: bool,
}

impl Drop for Capture {
    fn drop(&mut self) {
        if let Some(p) = &self.pool {
            p.release(self.charged);
        }
    }
}

/// Buffered writer into a VFS file. Opening already created/truncated the file.
pub struct FileSink {
    fs: Arc<dyn Vfs>,
    path: String,
    buf: Vec<u8>,
}

impl FileSink {
    fn flush_buf(&mut self) -> io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let r = self.fs.write(&self.path, &self.buf, WriteMode::Append);
        self.buf.clear();
        r.map_err(|e| io::Error::other(e.to_string()))
    }
}

pub enum Sink {
    Null,
    Capture(Capture),
    File(FileSink),
    Pipe(PipeWriter),
}

/// A shareable output stream.
#[derive(Clone)]
pub struct Output {
    inner: Arc<Mutex<Sink>>,
    budget: Option<Arc<Budget>>,
}

impl Output {
    pub fn null() -> Self {
        Output { inner: Arc::new(Mutex::new(Sink::Null)), budget: None }
    }

    /// Capture up to `limit` bytes. With `strict`, overflowing fails the write; otherwise it truncates.
    pub fn capture(limit: usize, strict: bool, pool: Option<Arc<Pool>>, budget: Option<Arc<Budget>>) -> Self {
        Output {
            inner: Arc::new(Mutex::new(Sink::Capture(Capture { data: Vec::new(), limit, truncated: false, pool, charged: 0, strict }))),
            budget,
        }
    }

    /// Open a VFS file for writing (creating or truncating it now, like a shell does).
    pub fn file(fs: Arc<dyn Vfs>, path: &str, append: bool, budget: Option<Arc<Budget>>) -> Result<Self, jadebox_vfs::VfsError> {
        fs.write(path, b"", if append { WriteMode::Append } else { WriteMode::Truncate })?;
        Ok(Output { inner: Arc::new(Mutex::new(Sink::File(FileSink { fs, path: path.to_string(), buf: Vec::new() }))), budget })
    }

    pub fn pipe(w: PipeWriter, budget: Option<Arc<Budget>>) -> Self {
        Output { inner: Arc::new(Mutex::new(Sink::Pipe(w))), budget }
    }

    /// Flush and detach the underlying sink (closes pipes so readers see EOF).
    pub fn close(&self) -> io::Result<()> {
        let mut g = self.inner.lock().unwrap();
        let r = match &mut *g {
            Sink::File(f) => f.flush_buf(),
            _ => Ok(()),
        };
        if matches!(&*g, Sink::Pipe(_) | Sink::File(_)) {
            *g = Sink::Null;
        }
        r
    }

    /// Take captured bytes (empty for non-capture sinks).
    pub fn take(&self) -> (Vec<u8>, bool) {
        let mut g = self.inner.lock().unwrap();
        match &mut *g {
            Sink::Capture(c) => {
                if let Some(p) = &c.pool {
                    p.release(c.charged);
                }
                c.charged = 0;
                (std::mem::take(&mut c.data), c.truncated)
            }
            _ => (Vec::new(), false),
        }
    }

    pub(crate) fn clear_budget(&mut self) {
        self.budget = None;
    }

    pub fn same(&self, other: &Output) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}

impl Write for &Output {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Some(b) = &self.budget {
            b.check().map_err(interrupted)?;
        }
        let mut g = self.inner.lock().unwrap();
        if let Sink::Pipe(p) = &*g {
            // Send without holding the lock so a full pipe never blocks other users of this handle.
            let tx = p.tx.clone();
            drop(g);
            let mut written = 0;
            while written < buf.len() {
                if let Some(b) = &self.budget {
                    b.check().map_err(interrupted)?;
                }
                let n = (buf.len() - written).min(PIPE_CHUNK);
                tx.send(buf[written..written + n].to_vec()).map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "broken pipe"))?;
                written += n;
            }
            return Ok(buf.len());
        }
        match &mut *g {
            Sink::Null => Ok(buf.len()),
            Sink::Capture(c) => {
                let room = c.limit.saturating_sub(c.data.len());
                let n = buf.len().min(room);
                if n < buf.len() {
                    if c.strict {
                        return Err(io::Error::new(io::ErrorKind::OutOfMemory, format!("pipe buffer limit of {} bytes exceeded", c.limit)));
                    }
                    c.truncated = true;
                }
                if let Some(p) = &c.pool {
                    if let Err(m) = p.try_charge(n as u64) {
                        return Err(io::Error::new(io::ErrorKind::OutOfMemory, m));
                    }
                    c.charged += n as u64;
                }
                c.data.extend_from_slice(&buf[..n]);
                Ok(buf.len())
            }
            Sink::File(f) => {
                f.buf.extend_from_slice(buf);
                if f.buf.len() >= 64 * 1024 {
                    f.flush_buf()?;
                }
                Ok(buf.len())
            }
            Sink::Pipe(_) => unreachable!(),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The three standard streams of a command.
#[derive(Clone)]
pub struct Io {
    pub stdin: Input,
    pub stdout: Output,
    pub stderr: Output,
}

/// `Read` adapter over an [`Input`].
pub struct InRef<'a>(pub &'a Input);
impl Read for InRef<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut r = self.0;
        r.read(buf)
    }
}

/// `Write` adapter over an [`Output`].
pub struct OutRef<'a>(pub &'a Output);
impl Write for OutRef<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut w = self.0;
        w.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
