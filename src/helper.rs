//! Takes video stills in a separate process. Video files come in endless varieties, and a fault
//! in a decoder would otherwise close the app or leave a worker stuck for good.
//!
//! Request: max size (u32), path length (u32), path. Reply: width, height (u32), RGBA pixels,
//! with a width of 0 when there is no picture.

use crate::decode::Pixels;
use crate::video::Grabber;
use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

pub const FLAG: &str = "--still-helper";
/// Longer than the helper's own limits, so this only matters when it is stuck.
const LIMIT: Duration = Duration::from_secs(25);

/// The helper's side. Ends when the app closes the pipe, including when the app is killed.
pub fn run() -> io::Result<()> {
    let (mut input, mut output) = (io::stdin().lock(), io::stdout().lock());
    let mut grabber = None;
    loop {
        let mut head = [0; 8];
        if input.read_exact(&mut head).is_err() {
            return Ok(());
        }
        let [max, len] = numbers(head);
        let mut path = vec![0; len as usize];
        input.read_exact(&mut path)?;
        if grabber.is_none() {
            grabber = Grabber::new().ok();
        }
        let still = grabber.as_ref().and_then(|g| g.still(Path::new(OsStr::from_bytes(&path)), max));
        match still {
            Some(p) => {
                output.write_all(&(p.width as u32).to_le_bytes())?;
                output.write_all(&(p.height as u32).to_le_bytes())?;
                output.write_all(&p.rgba)?;
            }
            None => {
                output.write_all(&[0; 8])?;
                // Start clean after a damaged file.
                grabber = None;
            }
        }
        output.flush()?;
    }
}

fn numbers(b: [u8; 8]) -> [u32; 2] {
    [u32::from_le_bytes([b[0], b[1], b[2], b[3]]), u32::from_le_bytes([b[4], b[5], b[6], b[7]])]
}

struct Process {
    child: Child,
    input: ChildStdin,
    output: ChildStdout,
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The app's side. Starts the helper when first needed, and again if it fails.
#[derive(Default)]
pub struct Helper(Option<Process>);

impl Helper {
    pub fn still(&mut self, path: &Path, max: u32) -> Option<Pixels> {
        if self.0.is_none() {
            self.0 = start().ok();
        }
        match ask(self.0.as_mut()?, path, max) {
            Ok(p) => p,
            Err(_) => {
                self.0 = None;
                None
            }
        }
    }
}

fn start() -> io::Result<Process> {
    // Unlike the program's path, this still works after an upgrade replaces the file.
    let mut child = Command::new("/proc/self/exe")
        .arg(FLAG)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let (input, output) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    Ok(Process { child, input, output })
}

fn ask(p: &mut Process, path: &Path, max: u32) -> io::Result<Option<Pixels>> {
    let path = path.as_os_str().as_bytes();
    let request = [&max.to_le_bytes(), &(path.len() as u32).to_le_bytes(), path].concat();
    p.input.write_all(&request)?;
    let end = Instant::now() + LIMIT;
    let mut head = [0; 8];
    read(&mut p.output, &mut head, end)?;
    let [w, h] = numbers(head);
    if w == 0 {
        return Ok(None);
    }
    if w > max || h > max {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut rgba = vec![0; w as usize * h as usize * 4];
    read(&mut p.output, &mut rgba, end)?;
    Ok(Some(Pixels { width: w as usize, height: h as usize, rgba }))
}

/// Fills the buffer, or gives up at the time given.
fn read(from: &mut ChildStdout, mut buf: &mut [u8], end: Instant) -> io::Result<()> {
    while !buf.is_empty() {
        let left = end.saturating_duration_since(Instant::now()).as_millis() as i32;
        let mut fd = libc::pollfd { fd: from.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd.
        match unsafe { libc::poll(&mut fd, 1, left) } {
            0 => return Err(io::ErrorKind::TimedOut.into()),
            n if n < 0 => {
                let e = io::Error::last_os_error();
                if e.kind() != io::ErrorKind::Interrupted {
                    return Err(e);
                }
            }
            _ => match from.read(buf)? {
                0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                n => buf = &mut buf[n..],
            },
        }
    }
    Ok(())
}
