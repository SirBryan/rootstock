# linux-user

What a static arm64 Linux program needs around its code: its file loaded, its first stack, and answers to its system
calls. It does not run the code; [`run-user`](../run-user) does.

- `Process::load` puts a program into memory and says where it starts.
- `Process::call` answers one system call, and its `Outcome` says how to go on.
- Guest memory is reached through the trait `Memory`, and files, output, time and randomness through `Os`. `StdOs` is
  the `Os` of an ordinary process; the tests use one of their own.

It is for tests of the translator with real programs, and not a Linux: one process with one thread, a read-only file
system, and no signal handlers. A call it does not know gives `ENOSYS`, and is reported through `Os::unsupported`.

## Where things are

- `src/elf.rs`, `src/load.rs`: the program's file, and the memory and stack it starts with.
- `src/space.rs`: which addresses are in use. `src/memory.rs`: the trait for reaching them.
- `src/calls.rs`: the system calls. `src/os.rs`, `src/std_os.rs`: the outside.
