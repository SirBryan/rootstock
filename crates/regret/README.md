# regret

Counts what a bound had thrown away and somebody needed again. Tables, lists and caches here all have bounds, and one that is
too small shows nowhere: what went is made again, and that looks like work.

The same goes for what is undone for another reason, as links between units are.

Every bound that throws something away has a name in one list, `bounds!` in [`src/lib.rs`](src/lib.rs). Its owner says three things:

- `thrown`: this went because there was no more room.
- `needed`: somebody is about to make this. If it went before, its `Again` takes what it cost to have it back.
- `filled`: so much of the bound is in use.

What something is, is said by a hash. The last 4,096 that went are known for each name. Where many more go, one of 256 at the least is
looked at and counts for all, so what was thrown some million ago is known too.

A monitor with the feature `counts` turns this on, and tells one line for each name, the dearest first:

    counts: regret NAME thrown N, needed again M, cost C cycles, full at most P %

A `?` is not 0: nobody has said it. Without that feature nothing here has a size, and every call is empty, but for `src/locks.rs`: the word of a
lock names the place that took it, and whoever waited learns which place that was and how long it took, in every build.

`src/audit.rs` is the test that no bound is forgotten: it looks through the sources of `cache`, `mmu`, `runtime` and `monitor` for constants
that something is as long as, is cut to, or is compared with by more or less, and for shares: lines that divide a size by a number, or end it
at some MiB. A share has the name of the field or variable that it is for. Each has to be in `bounds!`, or in `OTHERS` with the reason why it
throws nothing away. Those that throw something away and don't say so yet are in `NOT_YET`. It can't see a bound that is a bare number
elsewhere, as in `.take(8)`.

The tests of this crate count, `cargo nextest run -p regret`. What the owners say is tested where they are, with `--features regret/counts`.
