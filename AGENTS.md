# Working on Open Nexys without wasting compute

For people and coding agents. [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) explains the code;
this is about running it on a small computer (the project is developed on 2 cores and 4 GB of
memory, often with several sessions at once).

- **One heavy command at a time.** Prefix builds, test runs and large simulations with
  `scripts/heavy` (Linux). It queues them across checkouts and sessions, then refuses to start
  when the disk is nearly full.
- **Build the crate you changed.** `cargo test -p open-nexys-fabric`, not `--workspace`. Leave
  the full `--workspace` clippy and test run to CI, or run it once before pushing.
- **Do not run the whole suite in `--release`.** Release builds link slowly by design; use them
  to ship and for the final numbers of a benchmark.
- **Reuse the checkout.** A new worktree compiles every dependency again (tens of minutes
  here). Keep one and switch branches in it.
- **Do not poll.** Wait for CI with one `gh run watch <id> --exit-status`, and for a local job
  by running it in the foreground, not with `sleep` loops.
- **Mind the disk.** Old builds pile up in `target/debug`. Delete `target/debug/incremental`
  first; `cargo clean` costs a full rebuild.
- **Large waveforms** are read into memory whole. Keep test simulations short: a 1 GB `.ghw`
  froze this computer.
