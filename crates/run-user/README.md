# run-user

Runs translated code in an ordinary x86-64 process, on Linux or macOS. The translator is tested here, without a virtual
machine.

- `Tester` runs single instructions and short sequences on given registers and memory. It is the `Machine` that
  [`a64-tests`](../a64-tests) compares with a real chip.
- `run-user` runs a whole static arm64 Linux program, with [`linux-user`](../linux-user) for its system calls:

```sh
cargo run --release -p run-user -- FILE [ARGS...]
```

It ends with the program's status, with 128 and the signal's number if a signal ended the program, or with 125 if
`run-user` itself failed. The program sees one thread and a read-only file system.

For now this command uses a small stand-in for the translator, which knows few instructions. `Tester` takes any
translator, and [`xlate`'s tests](../xlate/tests) give it the real one.

## Where things are

- `src/code.rs`: memory for units, and their stubs.
- `src/thread.rs` and `src/thread/`: into translated code and out of it, by stubs and by signals.
- `src/tester.rs`: one instruction case. `src/program.rs`, `src/main.rs`: one program.

It takes over SIGSEGV, SIGBUS, SIGTRAP, SIGFPE and SIGURG of its process, and passes on what does not come from
translated code. On a host that is not x86-64 the crate is empty.
