//! Decoded-frame pipe for external UIs (the C# front-end, Issue: C# UI).
//!
//! The Rust client process decodes H.264 as usual; when `--frame-pipe NAME`
//! is given, every decoded frame is additionally written to the Windows
//! named pipe `\\.\pipe\NAME` so a UI written in another language (C#
//! WinForms/WPF) can render it without owning the codec/streaming logic.
//! Packet format (little-endian): [seq u32][width u16][height u16]
//! [len u32][RGBA bytes]. Input travels the other way as JSON lines on the
//! client's stdin (wire `InputEvent` format, see `app::client`).

use crate::capture::RawFrame;
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Write one frame packet: seq u32 LE, width u16 LE, height u16 LE,
/// payload length u32 LE, then the raw RGBA bytes.
pub fn write_frame_packet<W: Write>(w: &mut W, seq: u32, frame: &RawFrame) -> io::Result<()> {
    let mut header = [0u8; 12];
    header[0..4].copy_from_slice(&seq.to_le_bytes());
    header[4..6].copy_from_slice(&(frame.width.min(0xFFFF) as u16).to_le_bytes());
    header[6..8].copy_from_slice(&(frame.height.min(0xFFFF) as u16).to_le_bytes());
    header[8..12].copy_from_slice(&(frame.rgba.len() as u32).to_le_bytes());
    w.write_all(&header)?;
    w.write_all(&frame.rgba)?;
    w.flush()
}

/// Read one frame packet (counterpart of `write_frame_packet`, used by tests).
pub fn read_frame_packet<R: Read>(r: &mut R) -> io::Result<Option<(u32, u16, u16, Vec<u8>)>> {
    let mut header = [0u8; 12];
    match r.read_exact(&mut header) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let seq = u32::from_le_bytes(header[0..4].try_into().unwrap());
    let width = u16::from_le_bytes(header[4..6].try_into().unwrap());
    let height = u16::from_le_bytes(header[6..8].try_into().unwrap());
    let len = u32::from_le_bytes(header[8..12].try_into().unwrap()) as usize;
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf)?;
    Ok(Some((seq, width, height, buf)))
}

/// Serve decoded frames on a named pipe until `stop` is set or the reader
/// disconnects. Polls the shared latest-frame slot at ~200 Hz and only
/// sends frames whose decode sequence changed.
pub fn serve_frames(
    pipe_name: &str,
    latest: Arc<Mutex<Option<RawFrame>>>,
    frame_seq: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
) {
    #[cfg(windows)]
    {
        if let Err(e) = serve_frames_windows(pipe_name, &latest, &frame_seq, &stop) {
            eprintln!("frame-pipe: {e}");
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (pipe_name, latest, frame_seq, stop);
        eprintln!("frame-pipe: nur unter Windows verfuegbar");
    }
}

#[cfg(windows)]
fn serve_frames_windows(
    pipe_name: &str,
    latest: &Arc<Mutex<Option<RawFrame>>>,
    frame_seq: &Arc<AtomicU64>,
    stop: &Arc<AtomicBool>,
) -> io::Result<()> {
    use std::ffi::c_void;
    use std::os::windows::io::FromRawHandle;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateNamedPipeW(
            name: *const u16,
            open_mode: u32,
            pipe_mode: u32,
            max_instances: u32,
            out_buffer_size: u32,
            in_buffer_size: u32,
            default_time_out: u32,
            security: *mut c_void,
        ) -> *mut c_void;
        fn ConnectNamedPipe(pipe: *mut c_void, overlapped: *mut c_void) -> i32;
        fn GetLastError() -> u32;
    }

    const PIPE_ACCESS_OUTBOUND: u32 = 0x0000_0002;
    const PIPE_TYPE_BYTE: u32 = 0x0000_0000;
    const PIPE_WAIT: u32 = 0x0000_0000;
    const ERROR_PIPE_CONNECTED: u32 = 535;
    const INVALID_HANDLE_VALUE: isize = -1;

    let full_name = if pipe_name.contains('\\') {
        pipe_name.to_string()
    } else {
        format!(r"\\.\pipe\{pipe_name}")
    };
    let name_w: Vec<u16> = full_name.encode_utf16().chain(std::iter::once(0)).collect();
    let handle = unsafe {
        CreateNamedPipeW(
            name_w.as_ptr(),
            PIPE_ACCESS_OUTBOUND,
            PIPE_TYPE_BYTE | PIPE_WAIT,
            1,
            8 * 1024 * 1024,
            0,
            0,
            std::ptr::null_mut(),
        )
    };
    if handle as isize == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // Wait for the UI process to connect (poll so `stop` stays responsive).
    loop {
        if stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        let connected = unsafe { ConnectNamedPipe(handle, std::ptr::null_mut()) };
        if connected != 0 {
            break;
        }
        let err = unsafe { GetLastError() };
        if err == ERROR_PIPE_CONNECTED {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let mut pipe = unsafe { std::fs::File::from_raw_handle(handle as _) };
    let mut last_seq: u64 = 0;
    while !stop.load(Ordering::SeqCst) {
        let seq = frame_seq.load(Ordering::Relaxed);
        if seq != last_seq && seq > 0 {
            let frame = latest.lock().unwrap().clone();
            if let Some(frame) = frame {
                if write_frame_packet(&mut pipe, seq as u32, &frame).is_err() {
                    break; // reader gone
                }
                last_seq = seq;
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn frame_packet_roundtrip() {
        let frame = RawFrame::new(2, 2, (0..16).collect());
        let mut buf = Vec::new();
        write_frame_packet(&mut buf, 42, &frame).unwrap();
        let mut cur = Cursor::new(buf);
        let (seq, w, h, data) = read_frame_packet(&mut cur).unwrap().unwrap();
        assert_eq!(seq, 42);
        assert_eq!((w, h), (2, 2));
        assert_eq!(data, (0..16).collect::<Vec<u8>>());
        // Clean EOF after the packet reads as None.
        assert!(read_frame_packet(&mut cur).unwrap().is_none());
    }
}
