# run-user

Runs translated code in an ordinary x86-64 process, on Linux or macOS. The translator is tested here, without a virtual
machine.

- `Tester` runs single instructions and short sequences on given registers and memory. It is the `Machine` that
  [`a64-tests`](../a64-tests) compares with a real chip.
- `run-user` runs a whole static arm64 Linux program, with [`linux-user`](../linux-user) for its system calls:

```sh
cargo run --release -p run-user -- [--store FILE] PROGRAM [ARGS...]
```

With a store, what is translated is kept in that file, and the next run takes it from there. It holds the program's code
in another form, so treat it as you would the program. Units are only taken from it by the build of `run-user`, and on
the kind of CPU, that they were made by and for.

It ends with the program's status, with 128 and the signal's number if a signal ended the program, or with 125 if
`run-user` itself failed. The program sees one thread and a read-only file system.

It uses [`xlate`](../xlate). Where that does not know an instruction yet, the program ends with signal 4, and the message
says which word it was. `Tester` takes any translator: xlate's own tests give it xlate, and the ones here a small
one, in `src/small.rs`, whose units they know byte by byte.

Real programs, busybox, Lua, SQLite's own tests, a C compiler and Python among them, are built in a container on an ARM
host with Docker, where each also shows what is right. Any x86-64 host then compares, without a store and with one:

```sh
cargo xtask programs make DIR
cargo xtask programs run DIR [NAME...]
```

`cargo xtask programs speed DIR` compares the time of nine loads with that of the same programs made for x86-64, and
with `--hot NAME` it says where the time of one goes.

What a unit costs from the file, and what to translate it:

```sh
cargo bench -p run-user --profile dist --bench store
```

## Where things are

- `src/code.rs`: memory for units, and their stubs.
- `src/thread.rs` and `src/thread/`: into translated code and out of it, by stubs and by signals.
- `src/tester.rs`: one instruction case. `src/program.rs`, `src/main.rs`: one program.
- `src/store.rs`: the translation file as an ordinary file.
- `src/features.rs`: what the host's CPU has beyond the least. `run-user` translates for all of it.

It takes over SIGSEGV, SIGBUS, SIGTRAP, SIGFPE and SIGURG of its process, and passes on what does not come from
translated code. On a host that is not x86-64 the crate is empty.
