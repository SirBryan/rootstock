//! `disk DIRECTORY arm QEMU MONITOR PROGRAMS [pc QEMU PROGRAM] -- [WAY...]`: a virtual machine reads its disk through QEMU, in each
//! way that QEMU can do it: an ARM one on the monitor, and an ordinary x86-64 one. `cargo xtask disk` builds the files and starts this.
//!
//! The disk is a file in DIRECTORY that the host has in its memory, below an empty overlay. A way has some of these words, with a `+`
//! between: `threads` or `uring` for how QEMU reads, `loop` for a thread of its own for the disk, `raw` for a disk without the overlay,
//! `cold` for one that the host's memory loses all the time. With `storm` nothing is measured: the ARM machine looks whether an interrupt
//! of the disk's is lost or sent twice, in DISK_ROUNDS rounds of 16 reads, 10,000 if that isn't set. With `flash` it
//! makes so many single reads instead, each beside another vCPU's write to the flash memory, for which QEMU waits in that vCPU's thread.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod on_kvm {
    use std::error::Error;
    use std::fs::{self, File};
    use std::io::{BufRead, BufReader, BufWriter, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::FileExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    use std::sync::mpsc::channel;
    use std::time::{Duration, Instant};

    use bare::{BESIDE_FLASH, CASES, DISK, LOAD, PROGRAMS};
    use run_vm::flat;

    const SIZE: u64 = 256 << 20;
    const CLUSTER: u64 = 64 << 10;
    const LIMIT: Duration = Duration::from_secs(240);
    const WORDS: [&str; 7] = ["threads", "uring", "loop", "raw", "cold", "storm", "flash"];
    /// Bytes of `virt`'s flash memory.
    const FLASH: u64 = 64 << 20;

    /// QEMU for a machine, with what it needs besides a disk.
    struct Machine {
        name: &'static str,
        qemu: String,
        options: String,
    }

    pub(super) fn main() -> Result<(), Box<dyn Error>> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let at = args.iter().position(|&arg| arg == "--");
        let (files, ways) = args.split_at(at.unwrap_or(args.len()));
        let [directory, "arm", qemu, monitor, programs, pc @ ..] = files else {
            return Err(
                "usage: disk DIRECTORY arm QEMU MONITOR PROGRAMS [pc QEMU PROGRAM] -- [WAY...]"
                    .into(),
            );
        };
        let ways = match ways {
            [] | ["--"] => &["threads"],
            [_, ways @ ..] => ways,
        };
        if let Some(word) = ways
            .iter()
            .flat_map(|way| way.split('+'))
            .find(|word| !WORDS.contains(word))
        {
            return Err(format!("{word} is none of {WORDS:?}").into());
        }
        let directory =
            Directory(Path::new(directory).join(format!("disk-{}", std::process::id())));
        fs::create_dir(&directory.0)?;
        let mut monitor = fs::read(monitor)?;
        if monitor.starts_with(b"\x7fELF") {
            monitor = flat(&monitor)?;
        }
        let monitor_at = directory.0.join("monitor");
        fs::write(&monitor_at, monitor)?;
        let number = (PROGRAMS.len()
            + CASES
                .iter()
                .position(|case| case.name == DISK)
                .ok_or("there is no such case")?) as u64;
        let mut machines = vec![Machine {
            name: "arm",
            qemu: (*qemu).into(),
            options: format!(
                "-accel rootstock,monitor={},x-x0=NUMBER -M virt,highmem-ecam=off -cpu max,cntfrq=24000000 \
                 -device loader,force-raw=on,file={programs},addr={LOAD} -device loader,addr={LOAD},cpu-num=0",
                monitor_at.display()
            ),
        }];
        if let ["pc", qemu, program] = pc {
            machines.push(Machine {
                name: "x86-64",
                qemu: (*qemu).into(),
                // The device is the way out for a program without a system.
                options: format!(
                    "-accel kvm -M q35 -cpu host,+invtsc -bios {program} -device isa-debug-exit,iobase=0x501,iosize=4"
                ),
            });
        }
        let is_storm = |word| ["storm", "flash"].contains(&word);
        let raw = directory.0.join("raw");
        fill(&raw)?;
        for way in ways.iter().filter(|way| way.split('+').any(is_storm)) {
            let rounds =
                std::env::var("DISK_ROUNDS").map_or(Ok(10_000), |rounds| rounds.parse::<u64>())?;
            let effort = if way.split('+').any(|word| word == "flash") {
                rounds | BESIDE_FLASH
            } else {
                rounds.max(2)
            };
            println!("{way}:");
            for line in start(&machines[0], way, &directory.0, (effort << 32) | number)? {
                println!("  {line}");
            }
        }
        for way in ways.iter().filter(|way| !way.split('+').any(is_storm)) {
            let is_cold = way.split('+').any(|word| word == "cold");
            let all = while_losing(&raw, is_cold, || -> Result<_, Box<dyn Error>> {
                println!(
                    "{way}: us since the request was begun, the middle of 1000; the doorbell is how long the store to it took"
                );
                for len in [4 << 10, 16 << 10, 64 << 10, 256 << 10] {
                    println!(
                        "  a process on this host reads {:3} KiB in {:.1}",
                        len >> 10,
                        by_a_process(&raw, len)?
                    );
                }
                machines
                    .iter()
                    .map(|machine| {
                        start(machine, way, &directory.0, number)
                            .map(|lines| rows(&lines))
                            .map_err(|error| format!("{}, {way}: {error}", machine.name).into())
                    })
                    .collect::<Result<Vec<_>, Box<dyn Error>>>()
            })??;
            println!(
                "  {:26}{:>8}{:>10}{:>8}{:>8}{:>8}{:>8}",
                "", "", "doorbell", "taken", "done", "told", "mean"
            );
            let rows = all.first().map_or(0, Vec::len);
            for n in 0..rows {
                for (which, (machine, its)) in machines.iter().zip(&all).enumerate() {
                    let Some(row) = its.get(n) else { continue };
                    let name = if which == 0 { row.name.as_str() } else { "" };
                    let [written, rung, taken, done, told] = row.middle;
                    // Of one that slept only the end is known, and of one that looked only what it saw.
                    let known = |at: f64, before: f64| {
                        if at > before {
                            format!("{at:.1}")
                        } else {
                            "-".into()
                        }
                    };
                    println!(
                        "  {name:26}{:>8}{:10.1}{:>8}{:>8}{:>8}{:8.1}",
                        machine.name,
                        rung - written,
                        known(taken, rung),
                        known(done, rung),
                        known(told, done),
                        row.mean
                    );
                }
            }
        }
        Ok(())
    }

    struct Row {
        name: String,
        /// When each step was over.
        middle: [f64; 5],
        /// Of the last one.
        mean: f64,
    }

    struct Directory(PathBuf);

    impl Drop for Directory {
        fn drop(&mut self) {
            // What stays lies in a directory for such files.
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// The disk: each 4 KiB begin with their place.
    fn fill(raw: &Path) -> std::io::Result<()> {
        let mut file = BufWriter::new(File::create(raw)?);
        let mut page = [0x5a; 4096];
        for at in (0..SIZE).step_by(4096) {
            page[..8].copy_from_slice(&at.to_le_bytes());
            file.write_all(&page)?;
        }
        file.into_inner()?.sync_data()
    }

    /// Does something while the host's memory loses the file again and again, if it is to.
    fn while_losing<T>(raw: &Path, is_cold: bool, what: impl FnOnce() -> T) -> std::io::Result<T> {
        let (file, over) = (File::open(raw)?, AtomicBool::new(!is_cold));
        Ok(std::thread::scope(|scope| {
            scope.spawn(|| {
                while !over.load(Relaxed) {
                    // SAFETY: a file that is open. Whatever comes of it, nothing in this program's memory changes.
                    unsafe {
                        libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED)
                    };
                    std::thread::sleep(Duration::from_millis(2));
                }
            });
            let answer = what();
            over.store(true, Relaxed);
            answer
        }))
    }

    /// An empty qcow2 file over another, by the format's description: a header, the other's name, and one table with nothing in it.
    fn overlay(over: &Path, file: &Path) -> std::io::Result<()> {
        const NAME: u64 = 4096;
        let name = over.as_os_str().as_encoded_bytes();
        // Of two levels of tables the first alone is there. A table of the second has a cluster, with 8 bytes for each cluster of the disk.
        let entries = SIZE.div_ceil(CLUSTER * CLUSTER / 8) as u32;
        let mut head = Vec::from(*b"QFI\xfb");
        let mut put = |bytes: &[u8]| head.extend(bytes);
        put(&3u32.to_be_bytes());
        put(&NAME.to_be_bytes());
        put(&(name.len() as u32).to_be_bytes());
        put(&CLUSTER.ilog2().to_be_bytes());
        put(&SIZE.to_be_bytes());
        put(&0u32.to_be_bytes()); // not encrypted
        put(&entries.to_be_bytes());
        put(&(3 * CLUSTER).to_be_bytes()); // the first level
        put(&CLUSTER.to_be_bytes()); // the table of the tables that count who uses a cluster
        put(&1u32.to_be_bytes());
        put(&[0; 4 + 8 + 3 * 8]); // no snapshots, and no features
        put(&4u32.to_be_bytes()); // counts of 16 bits
        put(&104u32.to_be_bytes()); // so long is the header
        put(&0xe279_2aca_u32.to_be_bytes()); // the other file's format
        put(&3u32.to_be_bytes());
        put(b"raw\0\0\0\0\0");
        put(&[0; 8]);
        let file = File::create(file)?;
        file.write_all_at(&head, 0)?;
        file.write_all_at(name, NAME)?;
        file.write_all_at(&(2 * CLUSTER).to_be_bytes(), CLUSTER)?;
        // These four clusters are in use.
        file.write_all_at(&[0, 1, 0, 1, 0, 1, 0, 1], 2 * CLUSTER)?;
        file.set_len(4 * CLUSTER)
    }

    fn by_a_process(raw: &Path, len: usize) -> std::io::Result<f64> {
        const READS: u64 = 1000;
        let (file, mut into) = (File::open(raw)?, vec![0; len]);
        let mut times = Vec::new();
        for n in 0..READS {
            // Each place once: it has no common divisor with their number.
            let at = n * 619 % (SIZE / (256 << 10)) * (256 << 10);
            let since = Instant::now();
            file.read_exact_at(&mut into, at)?;
            times.push(since.elapsed().as_secs_f64() * 1e6);
        }
        times.sort_by(f64::total_cmp);
        Ok(times[times.len() / 2])
    }

    /// Puts a thread and this one onto one CPU, the last of those that this one may have.
    fn share_a_cpu(id: i32) {
        // SAFETY: a set of CPUs is bits, of which any are allowed.
        let mut may: libc::cpu_set_t = unsafe { std::mem::zeroed() };
        // SAFETY: a set of that size, for this thread.
        unsafe { libc::sched_getaffinity(0, size_of_val(&may), &raw mut may) };
        let all = libc::CPU_SETSIZE as usize;
        // SAFETY: a number that such a set has.
        let last = (0..all).rfind(|&cpu| unsafe { libc::CPU_ISSET(cpu, &may) });
        // SAFETY: as above.
        let mut one: libc::cpu_set_t = unsafe { std::mem::zeroed() };
        // SAFETY: as above.
        unsafe { libc::CPU_SET(last.unwrap_or(0), &mut one) };
        for id in [id, 0] {
            // SAFETY: only reads the set.
            if unsafe { libc::sched_setaffinity(id, size_of_val(&one), &raw const one) } != 0 {
                eprintln!("no CPU to share: {}", std::io::Error::last_os_error());
            }
        }
    }

    /// Runs a machine to its end, and gives what it wrote. `number`: what the ARM one has in `x0`.
    fn start(
        machine: &Machine,
        way: &str,
        directory: &Path,
        number: u64,
    ) -> Result<Vec<String>, Box<dyn Error>> {
        let has = |what: &str| way.split('+').any(|word| word == what);
        let raw = directory.join("raw");
        let (file, format) = if has("raw") {
            (raw, "raw")
        } else {
            let file = directory.join("overlay");
            overlay(&raw, &file)?;
            (file, "qcow2")
        };
        let mut command = Command::new(&machine.qemu);
        command.args(
            machine
                .options
                .replace("NUMBER", &number.to_string())
                .split_whitespace(),
        );
        command.args(["-m", "1G", "-nodefaults", "-display", "none"]);
        if has("flash") {
            let file = directory.join("flash");
            File::create(&file)?.set_len(FLASH)?;
            let flash = format!("if=pflash,unit=1,format=raw,file={}", file.display());
            command.args(["-smp", "2", "-drive", &flash]);
        } else {
            command.args(["-smp", "1"]);
        }
        command.args(["-serial", "stdio", "-action", "reboot=shutdown"]);
        let aio = if has("uring") { "io_uring" } else { "threads" };
        command.args([
            "-drive",
            &format!(
                "file={},file.locking=off,if=none,id=disk,format={format},cache=unsafe,aio={aio}",
                file.display()
            ),
        ]);
        let mut disk = String::from(
            "virtio-blk-pci,disable-legacy=on,num-queues=1,queue-size=256,drive=disk,romfile=",
        );
        if has("loop") {
            command.args(["-object", "iothread,id=own"]);
            disk += ",iothread=own";
        }
        command.args(["-device", &disk]);
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let (Some(out), Some(errors)) = (child.stdout.take(), child.stderr.take()) else {
            return Err("QEMU has no pipes".into());
        };
        let errors =
            std::thread::spawn(move || std::io::read_to_string(errors).unwrap_or_default());
        let (tell, heard) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if tell.send(line).is_err() {
                    break;
                }
            }
        });
        // What the main loop's thread is late for shows if it has to share a CPU. Its number is the process's, and the others are there by then.
        let over = Arc::new(AtomicBool::new(!has("flash")));
        let beside = std::thread::spawn({
            let (over, id) = (over.clone(), child.id() as i32);
            move || {
                std::thread::sleep(Duration::from_secs(1));
                if over.load(Relaxed) {
                    return;
                }
                share_a_cpu(id);
                while !over.load(Relaxed) {
                    std::hint::spin_loop();
                }
            }
        });
        let (since, mut lines) = (Instant::now(), Vec::new());
        while let Ok(line) = heard.recv_timeout(LIMIT.saturating_sub(since.elapsed())) {
            lines.push(line);
        }
        // It has ended, or never will.
        let _ = child.kill();
        child.wait()?;
        over.store(true, Relaxed);
        let _ = beside.join();
        if lines.last().is_none_or(|line| line != "all was read") {
            let errors = errors.join().unwrap_or_default();
            return Err(format!("it ended early\n{}\n{errors}", lines.join("\n")).into());
        }
        Ok(lines)
    }

    /// `N MiB, N ticks a second`, and then lines `NAME: written MIDDLE MEAN rung MIDDLE MEAN` and so on, in ticks.
    fn rows(lines: &[String]) -> Vec<Row> {
        let hertz = lines.iter().find_map(|line| {
            line.strip_suffix(" ticks a second")?
                .rsplit_once(' ')?
                .1
                .parse::<f64>()
                .ok()
        });
        let us = |ticks: f64| ticks * 1e6 / hertz.unwrap_or(f64::NAN);
        let row = |line: &String| {
            let (name, steps) = line.split_once(": written ")?;
            let steps: Vec<f64> = steps
                .split(' ')
                .filter_map(|word| word.parse().ok())
                .map(us)
                .collect();
            let [written, _, rung, _, taken, _, done, _, told, mean] = *steps else {
                return None;
            };
            Some(Row {
                name: name.into(),
                middle: [written, rung, taken, done, told],
                mean,
            })
        };
        lines.iter().filter_map(row).collect()
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    on_kvm::main()
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
fn main() {
    eprintln!("this needs Linux on x86-64");
}
