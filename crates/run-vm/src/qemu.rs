//! The same machine in QEMU: its `virt` board, whose memory, serial port and interrupt controller lie where [`Machine`]'s
//! do, under the accelerator that starts the monitor. QEMU is a program that is started, and no more.
//!
//! What [`Machine`] says of the monitor's heap and cache does not hold here, as QEMU has sizes of its own.
use crate::Error;
use crate::calls::End;
use crate::machine::{Control, Devices, Machine, Outcome, Terminal, Watcher, lock};
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{
    AtomicBool, AtomicU32,
    Ordering::{Relaxed, SeqCst},
};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Before each line of the monitor's log.
const LOG: &str = "rootstock: ";
/// In QEMU's own words, that the monitor asked for the end by its crash call.
const GAVE_UP: &str = "rootstock: the monitor has stopped";
const REFUSED: &str = "rootstock: this machine can't run that system";
const RAM: u64 = 1 << 30;
/// QEMU's name for its side of the interrupt controller.
const GIC: &str = "child<rootstock-arm-gicv3>";

/// A new directory, gone at the end.
struct Directory(PathBuf);

impl Directory {
    fn new() -> Result<Directory, Error> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "run-vm-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Relaxed)
        );
        let path = std::env::temp_dir().join(name);
        std::fs::create_dir(&path).map_err(|e| failed("making a directory", &e))?;
        Ok(Directory(path))
    }

    fn file(&self, name: &str, bytes: &[u8]) -> Result<PathBuf, Error> {
        let path = self.0.join(name);
        std::fs::write(&path, bytes).map_err(|e| failed("writing a file for QEMU", &e))?;
        Ok(path)
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        // What is left behind is in the directory for temporary files.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// QEMU, which does not outlive this.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        // Both fail only where it has ended.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn failed(what: &str, error: &std::io::Error) -> Error {
    Error::new(format!("{what}: {error}"))
}

/// The ways to QEMU's devices, open once QEMU has said the interrupt controller's name.
#[derive(Default)]
pub(crate) struct Wires {
    /// QEMU's interface for tests of its devices, and that name.
    lines: Mutex<Option<(BufReader<UnixStream>, String)>>,
    serial: Mutex<Option<UnixStream>>,
}

impl Wires {
    pub(crate) fn line(&self, spi: usize, up: bool) -> Result<(), Error> {
        let mut to = lock(&self.lines);
        let (stream, gic) = to.as_mut().ok_or_else(not_yet)?;
        let level = u8::from(up);
        let mut ask = || {
            writeln!(
                stream.get_mut(),
                "set_irq_in {gic} unnamed-gpio-in {spi} {level}"
            )?;
            let mut answer = String::new();
            stream.read_line(&mut answer)?;
            Ok(answer)
        };
        let answer = ask().map_err(|e| failed("raising a line in QEMU", &e))?;
        if answer.trim() == "OK" {
            Ok(())
        } else {
            Err(Error::new(format!("QEMU answered {answer:?} to a line")))
        }
    }

    pub(crate) fn send(&self, bytes: &[u8]) -> Result<(), Error> {
        let mut to = lock(&self.serial);
        to.as_mut()
            .ok_or_else(not_yet)?
            .write_all(bytes)
            .map_err(|e| failed("typing into QEMU's serial port", &e))
    }
}

fn not_yet() -> Error {
    Error::new("QEMU has not named its interrupt controller")
}

/// What QEMU does, as its two output streams tell.
enum Event {
    /// A line of QEMU's control protocol.
    Said(String),
    Gone,
}

pub(crate) fn run(machine: Machine, program: &Path) -> Result<Outcome, Error> {
    if machine.ram.at != RAM {
        return Err(Error::new("QEMU's RAM begins at 1 GiB"));
    }
    if machine.look.is_some() {
        return Err(Error::new("in QEMU, its own debugger looks at registers"));
    }
    if machine.from.is_some() || machine.looks_only || machine.suspend.is_some() {
        return Err(Error::new("a machine in QEMU is QEMU's to suspend"));
    }
    if machine.without_sha || machine.without_avx512 || machine.without_pcid {
        return Err(Error::new("QEMU shows all that the host's CPU has"));
    }
    if machine.without_steal_time || machine.without_hyperv || !machine.waits_inside {
        return Err(Error::new("QEMU uses all that the host's KVM has"));
    }
    if machine.engine.at != 0 {
        return Err(Error::new("QEMU's `virt` has no AES engine"));
    }
    if machine.keeps_out.is_some() || machine.host_sleeps.is_some() {
        return Err(Error::new("nothing holds a machine up in QEMU"));
    }
    if machine.forgets.is_some() || machine.small_pages || !machine.count.is_empty() {
        return Err(Error::new(
            "QEMU says nothing of its memory, nor of events of the CPU",
        ));
    }
    let directory = Directory::new()?;
    let bind = |name: &str| {
        let path = directory.0.join(name);
        let listener = UnixListener::bind(&path).map_err(|e| failed("binding a socket", &e))?;
        Ok::<_, Error>((listener, path))
    };
    let (lines, lines_at) = bind("lines")?;
    let (serial, serial_at) = bind("serial")?;
    let mut command = Command::new(program);
    command.args(options(&machine, &directory, &lines_at, &serial_at)?);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let started = Instant::now();
    let child = command.spawn().map_err(|e| failed("starting QEMU", &e))?;
    let mut qemu = Running(child);
    let (Some(mut stdin), Some(stdout), Some(stderr)) = (
        qemu.0.stdin.take(),
        qemu.0.stdout.take(),
        qemu.0.stderr.take(),
    ) else {
        return Err(Error::new("QEMU has no pipes"));
    };

    let wires = Wires::default();
    let text = Mutex::new(Text::default());
    let limit = machine.limit;
    let (mut watcher, mut listener) = (machine.watcher, machine.listener);
    let (typed, mut shows) = machine.terminal.map(|t| (t.typed, t.shows)).unzip();
    let over = AtomicBool::new(false);
    let mut console = Vec::new();
    let (tell, events) = channel();
    let mut asked = None;
    std::thread::scope(|scope| {
        let gone = tell.clone();
        scope.spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tell.send(Event::Said(line)).is_err() {
                    break;
                }
            }
            // Nobody listens any more once the end is known.
            let _ = gone.send(Event::Gone);
        });
        let (text, wires, console, over) = (&text, &wires, &mut console, &over);
        scope.spawn(move || read_errors(stderr, text, wires, &mut watcher));
        // Where QEMU does not get as far as its serial port, `opened` just closes.
        let (open, opened) = channel();
        scope.spawn(move || {
            if let Ok(serial) = opened.recv() {
                read_serial(serial, console, wires, &mut listener, |bytes| {
                    if let Some(shows) = &mut shows {
                        shows(bytes);
                    }
                });
            }
        });
        if let Some(typed) = typed {
            scope.spawn(move || Terminal::types(&typed, over, |bytes| wires.send(bytes)));
        }
        let connect = move || {
            let accept = |from: &UnixListener| from.accept().map(|(stream, _)| stream);
            let (lines, serial) = (accept(&lines)?, accept(&serial)?);
            // Its reader waits for it for as long as `connect` is there.
            let _ = open.send(serial.try_clone()?);
            Ok((lines, serial))
        };
        asked = control(&events, &mut stdin, connect, wires, started, limit);
        // A machine that was switched off writes its files and ends by itself.
        if matches!(asked, Some(End::Off | End::Reset)) {
            while started.elapsed() < limit && matches!(qemu.0.try_wait(), Ok(None)) {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        // Its pipes and sockets close with it, and so the threads end.
        let _ = qemu.0.kill();
        over.store(true, SeqCst);
    });
    let took = started.elapsed();
    let text = text.into_inner().unwrap_or_else(PoisonError::into_inner);
    let end = asked.unwrap_or_else(|| {
        if text.own.contains(GAVE_UP) {
            End::Crash
        } else if text.own.contains(REFUSED) {
            End::Refused
        } else {
            End::Broken(text.own.clone())
        }
    });
    Ok(Outcome {
        cpus: match end {
            End::Off | End::Reset => String::new(),
            _ => text.own,
        },
        end,
        saved: None,
        ran: Duration::ZERO,
        waits: (0, Duration::ZERO),
        log: text.log,
        console: String::from_utf8_lossy(&console).into_owned(),
        took,
        timeline: Vec::new(),
    })
}

fn options(
    machine: &Machine,
    directory: &Directory,
    lines: &Path,
    serial: &Path,
) -> Result<Vec<OsString>, Error> {
    let with = |before: &str, path: &Path, after: &str| {
        let mut option = OsString::from(before);
        option.push(path);
        option.push(after);
        option
    };
    let monitor = directory.file("monitor.bin", &machine.monitor)?;
    let x0 = match machine.linux {
        None => format!(",x-x0={}", machine.arm_x0),
        Some(_) => String::new(),
    };
    let mut set = with("rootstock,monitor=", &monitor, &x0);
    if let Some(store) = &machine.store {
        set.push(with(",store=", store, ""));
        set.push(format!(",store-size={}B", machine.store_len));
    }
    let mut options: Vec<OsString> = [
        "-M",
        "virt",
        // The counter runs as fast as an Apple chip's, not as `virt`'s own.
        "-cpu",
        "max,cntfrq=24000000",
        "-nodefaults",
        // Until `control` has the interrupt lines.
        "-S",
        "-display",
        "none",
        "-action",
        "reboot=shutdown",
        "-qmp",
        "stdio",
        "-qtest-log",
        "none",
    ]
    .map(OsString::from)
    .into();
    options.extend([
        "-accel".into(),
        set,
        "-smp".into(),
        machine.cpus.to_string().into(),
        "-m".into(),
        format!("{}B", machine.ram.len).into(),
        "-serial".into(),
        with("unix:", serial, ""),
        "-qtest".into(),
        with("unix:", lines, ""),
    ]);
    if let Some(linux) = &machine.linux {
        options.extend([
            "-kernel".into(),
            directory.file("kernel", &linux.kernel)?.into(),
            "-append".into(),
            linux.command_line.clone().into(),
        ]);
        if !linux.initramfs.is_empty() {
            options.push("-initrd".into());
            options.push(directory.file("initramfs", &linux.initramfs)?.into());
        }
    } else {
        options.push("-device".into());
        options.push(format!("loader,addr={},cpu-num=0", machine.arm_entry).into());
    }
    let (at, bytes) = &machine.firmware;
    if !bytes.is_empty() {
        // `virt` has its own flash memory from address 0 on.
        let mut flash = vec![0; *at as usize];
        flash.extend(bytes);
        options.extend(["-bios".into(), directory.file("flash", &flash)?.into()]);
    }
    for (n, (at, bytes)) in machine.load.iter().enumerate() {
        let file = directory.file(&format!("load-{n}"), bytes)?;
        options.push("-device".into());
        options.push(with(
            "loader,force-raw=on,file=",
            &file,
            &format!(",addr={at}"),
        ));
    }
    Ok(options)
}

#[derive(Default)]
struct Text {
    log: String,
    /// What QEMU itself says: errors, and the registers of a vCPU that stopped.
    own: String,
}

/// Sorts QEMU's error stream into the monitor's log and its own words, until it closes.
fn read_errors(stream: impl Read, text: &Mutex<Text>, wires: &Wires, watcher: &mut Watcher) {
    let control = Control(Devices::Qemu(wires));
    let mut stream = BufReader::new(stream);
    let mut bytes = Vec::new();
    while let Ok(1..) = stream.read_until(b'\n', &mut bytes) {
        let line = String::from_utf8_lossy(&bytes);
        let line = line.trim_end_matches('\n');
        let (to, line) = match line.strip_prefix(LOG) {
            Some(line) => (true, line),
            None => (false, line),
        };
        {
            let mut text = lock(text);
            let to = if to { &mut text.log } else { &mut text.own };
            to.push_str(line);
            to.push('\n');
        }
        if to {
            watcher(line, &control);
        }
        bytes.clear();
    }
}

/// Collects what the ARM system sends, until QEMU closes the port. `shows` gets it as it comes, `listener` by whole lines.
fn read_serial(
    mut stream: UnixStream,
    console: &mut Vec<u8>,
    wires: &Wires,
    listener: &mut Watcher,
    mut shows: impl FnMut(&[u8]),
) {
    let control = Control(Devices::Qemu(wires));
    let (mut heard, mut some) = (0, [0; 4096]);
    while let Ok(many @ 1..) = stream.read(&mut some) {
        shows(&some[..many]);
        console.extend(&some[..many]);
        while let Some(len) = console[heard..].iter().position(|&byte| byte == b'\n') {
            let line = String::from_utf8_lossy(&console[heard..heard + len]);
            listener(line.trim_end(), &control);
            heard += len + 1;
        }
    }
}

/// Holds QEMU's side of the conversation up to the machine's end. `None`: it stopped without a word
/// here, and what it wrote to its error stream says why.
fn control(
    events: &std::sync::mpsc::Receiver<Event>,
    stdin: &mut ChildStdin,
    connect: impl Fn() -> std::io::Result<(UnixStream, UnixStream)>,
    wires: &Wires,
    started: Instant,
    limit: Duration,
) -> Option<End> {
    // The answers come in order and are told apart by what is in them.
    let ask = concat!(
        r#"{"execute": "qmp_capabilities"}"#,
        r#"{"execute": "qom-list", "arguments": {"path": "/machine/unattached"}}"#,
        "\n"
    );
    // A QEMU that has already ended says so below.
    let _ = stdin.write_all(ask.as_bytes());
    loop {
        let left = limit.saturating_sub(started.elapsed());
        let said = match events.recv_timeout(left) {
            Ok(Event::Said(said)) => said,
            Ok(Event::Gone) | Err(RecvTimeoutError::Disconnected) => return None,
            Err(RecvTimeoutError::Timeout) => return Some(End::Late),
        };
        if let Some(gic) = name_of(&said, GIC) {
            // QEMU connected before it answered anything.
            if let Ok((lines, serial)) = connect() {
                let gic = format!("/machine/unattached/{gic}");
                *lock(&wires.lines) = Some((BufReader::new(lines), gic));
                *lock(&wires.serial) = Some(serial);
            }
            let _ = stdin.write_all(b"{\"execute\": \"cont\"}\n");
        } else if said.contains(r#""event": "SHUTDOWN""#) {
            if said.contains(r#""guest-shutdown""#) {
                return Some(End::Off);
            }
            if said.contains(r#""guest-reset""#) {
                return Some(End::Reset);
            }
            return None;
        } else if said.contains(r#""event": "STOP""#) {
            return None;
        }
    }
}

/// The name of the object of a type, from QEMU's list of `{"name": ..., "type": ...}` in any order.
fn name_of<'a>(list: &'a str, kind: &str) -> Option<&'a str> {
    let entry = list
        .split('}')
        .find(|entry| entry.contains(&format!("\"{kind}\"")))?;
    entry
        .split_once(r#""name": ""#)?
        .1
        .split_once('"')
        .map(|(name, _)| name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_object_is_found_by_its_type_in_either_order() {
        let list = r#"{"return": [{"name": "device[0]", "type": "child<max-arm-cpu>"}, {"type": "child<rootstock-arm-gicv3>", "name": "device[3]"}]}"#;
        assert_eq!(name_of(list, GIC), Some("device[3]"));
        assert_eq!(name_of(list, "child<max-arm-cpu>"), Some("device[0]"));
        assert_eq!(name_of(list, "child<max"), None);
    }
}
