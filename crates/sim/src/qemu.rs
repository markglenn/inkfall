//! `inkfall-sim --qemu -- QEMU ARGS...`: the window for the firmware running
//! in QEMU (`firmware/scripts/qemu.sh` starts it). QEMU runs as a child with
//! no display of its own; its UART1 is a socket to this window, which shows
//! the frames the firmware sends exactly as the simulator shows its own, and
//! sends back the events made from keys and the mouse (the wire is
//! `inkfall_core::link`). The card is this window's folder (`--sd`, as for
//! the simulator): the firmware asks for files and the window answers, so
//! the card can be any size and what the firmware writes (reading
//! positions, converted typefaces) stays, as it does for the simulator.
//! QEMU keeps the terminal: its log, and keys typed there still work.

use std::{
    io::{BufReader, ErrorKind, Read, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::PathBuf,
    process::{Child, Command, ExitCode},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

use embedded_graphics::prelude::*;
use embedded_graphics_simulator::{SimulatorDisplay, SimulatorEvent, Window, sdl2::Keycode};
use inkfall_core::{
    display::{Framebuffer, HEIGHT, Panel, RefreshMode, WIDTH},
    input::Event,
    link::{FRAME_HEADER, FRAME_MAGIC, REQUEST_MAGIC, encode_event, parse_frame_header, reply_header, serve},
    runner::{Gestures, Raw},
    settings::Frontlight,
};

use crate::host::DirStorage;
use crate::{Key, SimPanel, map_key, output_settings, touch_at};

type Frame = (RefreshMode, Frontlight, Box<Framebuffer>);

/// A headless run: these events, each sent once the screen has settled,
/// then the screen saved.
pub struct Script {
    pub keys: Vec<Event>,
    pub shot: Option<PathBuf>,
}

pub fn run(qemu: &[String], bw_only: bool, sd: PathBuf, script: Option<Script>) -> ExitCode {
    let Some((program, args)) = qemu.split_first() else {
        eprintln!("inkfall-sim: --qemu needs the QEMU command after --");
        return ExitCode::FAILURE;
    };
    let sock = std::env::temp_dir().join(format!("inkfall-qemu-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&sock);
    let listener = match UnixListener::bind(&sock) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("inkfall-sim: {}: {e}", sock.display());
            return ExitCode::FAILURE;
        }
    };
    let mut qemu_cmd = Command::new(program);
    // SAFETY: prctl only, between fork and exec. If this window dies without
    // stopping QEMU (killed, crashed), the kernel stops QEMU too. Linux only:
    // elsewhere QEMU is stopped when the window closes, not when it is killed.
    #[cfg(target_os = "linux")]
    unsafe {
        use std::os::unix::process::CommandExt;
        qemu_cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    let mut child = match qemu_cmd
        .args(args)
        .arg("-chardev")
        .arg(format!("socket,id=link,path={}", sock.display()))
        .arg("-serial")
        .arg("chardev:link")
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("inkfall-sim: starting {program}: {e}");
            return ExitCode::FAILURE;
        }
    };
    let code = view(&listener, &mut child, bw_only, sd, script);
    stop(&mut child);
    let _ = std::fs::remove_file(&sock);
    code
}

fn view(listener: &UnixListener, child: &mut Child, bw_only: bool, sd: PathBuf, script: Option<Script>) -> ExitCode {
    // QEMU connects as it starts.
    let _ = listener.set_nonblocking(true);
    let stream = loop {
        match listener.accept() {
            Ok((s, _)) => break s,
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                if let Ok(Some(status)) = child.try_wait() {
                    eprintln!("inkfall-sim: QEMU exited before connecting ({status})");
                    return ExitCode::FAILURE;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                eprintln!("inkfall-sim: waiting for QEMU: {e}");
                return ExitCode::FAILURE;
            }
        }
    };
    let _ = stream.set_nonblocking(false);
    // Events from here and replies from the receiving thread: each message
    // written whole, under the lock.
    let writer = match stream.try_clone() {
        Ok(s) => Arc::new(Mutex::new(s)),
        Err(e) => {
            eprintln!("inkfall-sim: {e}");
            return ExitCode::FAILURE;
        }
    };
    let (tx, frames) = mpsc::channel();
    let replies = writer.clone();
    thread::spawn(move || receive(stream, replies, tx, DirStorage(sd)));

    let mut panel = SimPanel {
        display: SimulatorDisplay::new(Size::new(WIDTH, HEIGHT)),
        window: script.is_none().then(|| Window::new("Inkfall — X4 Pro in QEMU", &output_settings())),
        bw_only,
        full: 0,
        fast: 0,
        dirty: true,
        light: Frontlight::default(),
        last: None,
    };
    let clock = Instant::now();
    let now = || clock.elapsed().as_millis() as u64;
    let mut gestures = Gestures::new();
    let mut shown_at = Instant::now();
    let send = |ev| {
        let _ = writer.lock().unwrap().write_all(&encode_event(ev));
    };
    if let Some(script) = script {
        return play(script, &frames, &mut panel, send);
    }
    loop {
        match frames.try_recv() {
            Ok((mode, light, fb)) => {
                panel.set_light(light);
                let _ = panel.present(&fb, mode);
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                eprintln!("inkfall-sim: QEMU closed the link");
                return ExitCode::SUCCESS;
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
        let window = panel.window.as_mut().expect("window");
        if panel.dirty || shown_at.elapsed() >= Duration::from_secs(1) {
            window.update(&panel.display);
            panel.dirty = false;
            shown_at = Instant::now();
        }
        let input: Vec<_> = window.events().collect();
        for e in input {
            let raw = match e {
                SimulatorEvent::Quit | SimulatorEvent::KeyDown { keycode: Keycode::Escape | Keycode::Q, .. } => {
                    return ExitCode::SUCCESS;
                }
                SimulatorEvent::KeyDown { keycode, repeat: false, .. } => match map_key(keycode) {
                    Some(Key::Button(b)) => Some(Raw::ButtonDown(b)),
                    Some(Key::Event(ev)) => {
                        send(ev);
                        None
                    }
                    None => None,
                },
                SimulatorEvent::KeyUp { keycode, .. } => match map_key(keycode) {
                    Some(Key::Button(b)) => Some(Raw::ButtonUp(b)),
                    _ => None,
                },
                SimulatorEvent::MouseButtonDown { point, .. } => {
                    let (x, y) = touch_at(point);
                    Some(Raw::TouchDown { x, y })
                }
                SimulatorEvent::MouseMove { point } => {
                    let (x, y) = touch_at(point);
                    Some(Raw::TouchMove { x, y })
                }
                SimulatorEvent::MouseButtonUp { point, .. } => {
                    let (x, y) = touch_at(point);
                    Some(Raw::TouchUp { x, y })
                }
                _ => None,
            };
            if let Some(ev) = raw.and_then(|r| gestures.feed(r, now())) {
                send(ev);
            }
        }
        if let Some(ev) = gestures.poll(now()) {
            send(ev);
        }
        if let Ok(Some(status)) = child.try_wait() {
            eprintln!("inkfall-sim: QEMU exited ({status})");
            return ExitCode::SUCCESS;
        }
        let wait = gestures.deadline().map_or(15, |d| d.saturating_sub(now()).min(15));
        thread::sleep(Duration::from_millis(wait));
    }
}

/// Run a [`Script`]: wait for the screen to settle (a frame, then a quiet
/// spell), send the next event, and so on; then save the screen.
fn play(script: Script, frames: &mpsc::Receiver<Frame>, panel: &mut SimPanel, send: impl Fn(Event)) -> ExitCode {
    // QEMU is slow and an event may change nothing: wait long for the first
    // frame after one, then until frames stop.
    let settle = |panel: &mut SimPanel, first: Duration| -> bool {
        let mut wait = first;
        loop {
            match frames.recv_timeout(wait) {
                Ok((mode, light, fb)) => {
                    panel.set_light(light);
                    let _ = panel.present(&fb, mode);
                    wait = Duration::from_millis(1500);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => return true,
                Err(mpsc::RecvTimeoutError::Disconnected) => return false,
            }
        }
    };
    if !settle(panel, Duration::from_secs(120)) {
        eprintln!("inkfall-sim: QEMU closed the link");
        return ExitCode::FAILURE;
    }
    for ev in script.keys {
        eprintln!("inkfall-sim: sending {ev:?}");
        send(ev);
        if !settle(panel, Duration::from_secs(30)) {
            eprintln!("inkfall-sim: QEMU closed the link");
            return ExitCode::FAILURE;
        }
    }
    if let Some(path) = script.shot {
        if let Err(e) = panel.display.to_rgb_output_image(&output_settings()).save_png(&path) {
            eprintln!("inkfall-sim: writing {}: {e}", path.display());
            return ExitCode::FAILURE;
        }
        eprintln!("wrote {}", path.display());
    }
    eprintln!("refreshes: {} full, {} fast", panel.full, panel.fast);
    ExitCode::SUCCESS
}

/// What the firmware sends, until the link closes: frames, passed on to
/// the window, and card requests, answered from the folder here.
fn receive(stream: UnixStream, writer: Arc<Mutex<UnixStream>>, tx: mpsc::Sender<Frame>, mut card: DirStorage) {
    let mut stream = BufReader::with_capacity(1 << 16, stream);
    let mut magic = [0u8; 4];
    loop {
        // The next message's start: whatever came before it is dropped.
        let mut byte = [0u8; 1];
        if stream.read_exact(&mut byte).is_err() {
            return;
        }
        magic = [magic[1], magic[2], magic[3], byte[0]];
        if magic == FRAME_MAGIC {
            let mut header = [0u8; FRAME_HEADER];
            let mut fb = Box::new(Framebuffer::new());
            let (bw, odd) = fb.planes_mut();
            if stream.read_exact(&mut header).and_then(|_| stream.read_exact(bw)).and_then(|_| stream.read_exact(odd)).is_err() {
                return;
            }
            let (mode, light) = parse_frame_header(&header);
            if tx.send((mode, light, fb)).is_err() {
                return;
            }
        } else if magic == REQUEST_MAGIC {
            let mut len = [0u8; 4];
            if stream.read_exact(&mut len).is_err() {
                return;
            }
            let mut request = vec![0; u32::from_le_bytes(len) as usize];
            if stream.read_exact(&mut request).is_err() {
                return;
            }
            let reply = serve(&mut card, &request);
            let mut w = writer.lock().unwrap();
            if w.write_all(&reply_header(reply.len())).and_then(|_| w.write_all(&reply)).is_err() {
                return;
            }
        } else {
            continue;
        }
        magic = [0; 4];
    }
}

/// Ask QEMU to quit (SIGTERM, so it puts the terminal back), then make sure.
fn stop(child: &mut Child) {
    if child.try_wait().ok().flatten().is_some() {
        return;
    }
    let _ = Command::new("kill").arg(child.id().to_string()).status();
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(2) {
        if child.try_wait().ok().flatten().is_some() {
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
}
