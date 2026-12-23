# Fuzzing

Mutation fuzzing of everything that reads bytes the phone (or `ioreg`) controls. It runs on
stable Rust, on Linux and macOS, with no USB, phone or root.

```sh
cd fuzz
cargo run --release -- 60          # seconds, shared between the targets
cargo run --release -- 60 1234     # same, with a fixed seed
cargo run --release -- replay ntb 4e434d48...
```

A panic, a failed invariant or a hang prints the input as hex and exits non-zero. Overflow
checks and debug assertions are on. An abort (stack overflow, out of memory) kills the run
without printing the input; rerun with the printed seed to find the target.

| Target | Checks |
| --- | --- |
| `ntb`, `rndis_packets` | delivered frames lie inside the transfer and total no more than it |
| `ntb_params`, `rndis_replies` | negotiated limits stay in range; packed transfers respect them and round-trip |
| `ecm` | one frame at most, never longer than the MTU allows; packing needs no zero-length packet |
| `dhcp_reply` | options, leases and the client state machine |
| `ip_udp` | Ethernet, IPv4 and UDP helpers, and their round-trip |
| `descriptors` | CDC class descriptors |
| `bpf` | records stay in order and inside the read |
| `ioreg` | cut-off output never claims an interface is missing |

`build.rs` copies the parsers out of `../src`, so private items need no visibility change. It
fails by name if an item it copies is renamed, and it relies on rustfmt layout. The USB
control transfers themselves (`ncm::setup`, `rndis::initialize`) are left out.

When a failure is fixed, add its input as a unit test next to the code.
