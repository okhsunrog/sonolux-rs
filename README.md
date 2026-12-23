# Sonolux

Audio-reactive WS2812 strip controller: a desktop host, ESP32-C3 firmware,
and a desktop simulator. Rust 2024 throughout.

## Desktop

Rust is installed through rustup; `rust-toolchain.toml` pins the version so that new
Clippy lints cannot break CI on their own. Linux builds need ALSA, PipeWire, libclang,
udev, xkbcommon and Wayland development packages (the CI workflow lists Ubuntu package
names). On NixOS run `nix develop` (or `nix-shell`) first; it also provides the
libraries needed at run time.

```sh
cp config.example.toml config.toml
cargo run --locked -p sonolux-sim -- --pixels 60 --port 7777
# In another terminal:
cargo run --locked -p sonolux-host -- --config config.toml --control-only
```

Click Connect in the host. The example uses the local simulator. For hardware,
enter its IP and port or use Search network, which lists every compatible device
found via mDNS. Set `led.n_pixels` to the actual strip
length, from 2 to 480; it is sent to the device for effect coordinates and frame
validation. The simulator's `--pixels` controls its displayed physical length;
use the same value in the host. `--headless` runs the simulator without a window.

For audio, omit `--control-only`. Choose the input in the GUI; the choice is saved.
Command line options override it for one run:

```sh
cargo run --locked -p sonolux-host -- --list-audio-devices
cargo run --locked -p sonolux-host -- --audio-backend pipewire --audio-device 'input name'
cargo run --locked -p sonolux-host -- --audio-backend alsa
```

Names are case-insensitive substrings and must match one input within a backend.
For duplicate names, use an index from the device list, for example
`--audio-backend alsa --audio-device '#3'`. Indices apply within that backend.
Without a backend override, native PipeWire is tried first, followed by other available
backends if selecting, opening or playing the stream fails. The configured
sample rate must be supported by the backend; Sonolux does not resample PCM
itself, while PipeWire can convert from its graph format. When the input is
missing or stops, the GUI shows the reason and capture restarts by itself, retrying
every 1–15 seconds. Xruns and a changed default device do not interrupt it.
Buffers are requested small enough for at least one callback per frame.
JACK is not enabled; ALSA remains available as a fallback and a CPAL build dependency.
Run from your desktop user session so PipeWire can find its socket through
`XDG_RUNTIME_DIR` (normally `/run/user/$(id -u)`). Selecting `--audio-backend pipewire`
requires native PipeWire and disables fallback, which is useful for diagnostics.
PipeWire lists both recording sources and playback sinks as inputs: selecting a
sink captures the sound played to it (its monitor). Prefer a unique device name
when selecting a sink, since sources and sinks can have the same description.
Capture prefers stereo `f32` when offered by the backend.

The configuration path is logged at startup. Without `--config`, it is resolved
by confy under the existing application name `led-host` (typically
`~/.config/led-host/default-config.toml` on Linux). Device address, brightness,
mode, device effect, colors, visualization selection, frequency bounds and audio
input are saved there, or back to the explicitly selected file. Changes are written
half a second after the last one, using a temporary file, fsync and atomic rename.

## ESP32-C3

The firmware is a separate Cargo workspace with its own lockfile and pinned
nightly toolchain. Build from its directory so its target and build-std settings
are applied:

```sh
cd sonolux-esp
cargo build --locked --release
# With the intended ESP32-C3 attached, explicitly flash/run:
cargo run --locked --release
```

The runner uses probe-rs. Configure Wi-Fi over the board's own USB port:

```sh
cargo run --locked -p sonolux-host -- wifi                  # show the status
cargo run --locked -p sonolux-host -- wifi --ssid 'network' # asks for the password
cargo run --locked -p sonolux-host -- wifi --clear          # forget the stored network
```

`SONOLUX_WIFI_PASSWORD` replaces the prompt in scripts. The device stores the network
in flash **unencrypted** and restarts. SSID must contain 1–32 bytes; a WPA2 password
must contain 8–63 bytes, and an empty one selects an open network. Alternatively,
`SSID` and `PASSWORD` environment variables at build time compile a fallback network
into the image; do not publish such images. LED initialization, standalone effects and
USB setup do not depend on Wi-Fi.

Settings live in the default `nvs` partition in a private format that is not
compatible with ESP-IDF NVS; any previous contents are overwritten. Two alternating
sectors per record keep the old value if power fails during a write.

A panic is reported over RTT and then restarts the device. An 8-second hardware
watchdog does the same if the LED loop hangs.

LED data uses GPIO4 (SPI2 MOSI), GRB ordering, 3.2 MHz SPI and one full-frame DMA
buffer. The driver sends 480 pixels: 5760 encoded bytes plus 140 reset bytes
(14.75 ms on the wire, theoretical maximum 67 FPS). Effects use the negotiated
active length; unused capacity is black. Verify voltage levels, common ground,
power supply and physical timing for your actual strip.

## Protocol and lifecycle

Protocol v3 currently supports IPv4 and uses Ergot topics `sonolux/v3/request` and `sonolux/v3/status`.
Update host, simulator and firmware together; devices with an older protocol do not
answer and are left out of the network search. All commands and frames use one request topic, a random session
identifier and wrapping sequence number. Controls carry complete desired state
and are acknowledged after LED output succeeds. Unacknowledged controls are repeated
every 200 ms with a new sequence number, while frames keep flowing. Duplicate controls
are idempotent; stale packets cannot restore a stream after Stop. Pixel frames are not
retried.

The host connection runs on its own thread and is restored automatically. After 2
seconds of silence it opens a new socket and resumes the same session, sending the
complete state again. A device that has restarted answers `NoSession`; one owned by
another controller answers `Busy`. Both are shown in the GUI while attempts continue.

A full 480-pixel request with maximum serial numbers occupies **1471 bytes**,
including the Ergot header, within the 1472-byte IPv4 UDP payload limit. Messages
with malformed lengths or unsupported pixel counts are rejected. Each device
has one session owner. Heartbeats run every 500 ms; after 3 seconds without valid
session traffic the device releases ownership. Streaming output is cleared after 1
second without fresh frames. Disconnect and GUI close release the device immediately.

When a session ends, the strip goes dark unless "Keep running without this computer"
is enabled: then a device effect or solid color continues, and resumes after a power
cycle. The device stores that state once it has been unchanged for 5 seconds.
Streaming always needs the host. mDNS advertises protocol v3, probes a name
based on the hardware address, changes suffix on conflict and restarts after IP
changes. UDP listens on all local addresses so DHCP changes do not require a reboot.

This is a **trusted-LAN protocol**: session IDs prevent accidental stale traffic,
but are not authentication or encryption. Do not expose UDP 7777 to the Internet;
use network isolation or a VPN across untrusted networks. Pairing and encrypted
transport are outside this protocol.

## Rendering and DSP

Built-in effects retain the seven effect choices. Their implementations now
live in `sonolux-runtime`, replacing the old frame-rate-dependent library. They
advance in 16 ms simulation steps; changing render cadence does not change speed.
Stochastic catch-up after a pause is bounded to 128 steps. The visual timing and
appearance differ from the old library and should be checked on the physical strip.

The audio callback downmixes to mono into a preallocated lock-free queue. Every
contiguous PCM frame advances DSP, including silence and periods without a
connection. Overrun discards the queued prefix and resets FFT/filter history.
Silence gating happens after DSP and still updates the preview. The FFT uses a
Hamming window and zero padding; each triangular mel band sums magnitudes and
then squares the sum. This is a visualization signal, not calibrated acoustic
power or dB. Energy bars are relative to the loudest moment of roughly the last
15 seconds, so they follow the volume. Adaptive peak gain and temporal smoothing follow; plots use the
actual mel triangle center frequencies. FFT history and mel matrix allocations
are bounded to 65,536 samples and 4,194,304 coefficients.

Streaming RGB is gamma corrected on the host when configured; device-generated
effects and solid colors use device gamma. Device brightness scales output in
all modes, including an existing streaming frame. Failed writes remain dirty
and retry on the next render tick.

## Validation and dependencies

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --all-targets
cargo machete
cargo audit
# The same firmware checks, from its own directory:
cd sonolux-esp
cargo fmt --all -- --check
cargo clippy --locked --release -- -D warnings
cargo build --locked --release
cargo audit
```

CI builds both workspaces and runs desktop regression tests. Tests cover SPI
bytes, effect timing/length, DSP validation and silence, PCM loss, capture restarts,
state ordering, UDP handshake, device restarts, busy devices, lost acknowledgements,
delayed frames after Stop, standalone effects, power loss during flash writes, the USB
setup protocol and the maximum serialized frame. CI does not flash a device or prove
hardware timing.

Opt-in tests from a running desktop PipeWire/WirePlumber session:

```sh
# Capture the real default input; print sample count, RMS and peak (no recording saved).
cargo test --locked -p sonolux-host --lib opens_real_input_and_receives_pcm -- --ignored --nocapture
# Requires pw-loopback; creates temporary isolated sink/source nodes and removes them on exit.
cargo test --locked -p sonolux-host --test pipewire_audio -- --ignored --nocapture
```

The second test sends three known tones and silence through the live native
PipeWire graph, then captures both a source and a sink monitor through the
production audio adapter. It checks stereo downmix amplitude, PCM continuity,
FFT/mel peak locations, and Spectrum/Energy/Scroll output, including changes
between frequencies and black frames on silence. It does not play tones through
physical speakers or change default devices. These tests are ignored in normal
CI because they need a running audio session.

Registry dependencies and both lockfiles were updated, including major releases.
The ESP family is pinned together at upstream revision
`a56d1113c4b013789b812fffe5622d3f0e3dad49`: published esp-radio beta and published
HAL releases otherwise require incompatible HAL ranges. Ergot is pinned to
`5a5fab8234339ecdc252e18c41ef2676bd6bb091` in both workspaces. Keep each family
coherent when updating.
Some upstream transitive dependencies remain on older majors. In the ESP lockfile,
`crypto-common 0.1.7` pins `generic-array =0.14.7`, and `ccm 0.4.4` pins
`subtle =2.4`; Cargo cannot update those independently without changing upstream
requirements. The December 2026 RustSec audit found no known vulnerabilities after
updating `domain` (the mDNS parser) and `url`. Unmaintained, unsound and yanked
notices for transitive dependencies remain and are not suppressed in the audit output.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.
