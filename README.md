# Sonolux

Audio-reactive WS2812 strip controller: a desktop host, ESP32-C3 firmware,
and a desktop simulator. Rust 2024 throughout.

## Desktop

Use current stable Rust. Linux builds need ALSA, PipeWire, libclang, udev, xkbcommon and
Wayland development packages (the CI workflow lists Ubuntu package names).

```sh
cp config.example.toml config.toml
cargo run --locked -p sonolux-sim -- --pixels 60 --port 7777
# In another terminal:
cargo run --locked -p sonolux-host -- --config config.toml --control-only
```

Click Connect in the host. The example uses the local simulator. For hardware,
enter its IP or use Discover via mDNS. Set `led.n_pixels` to the actual strip
length, from 2 to 480; it is sent to the device for effect coordinates and frame
validation. The simulator's `--pixels` controls its displayed physical length;
use the same value in the host. `--headless` runs the simulator without a window.

For audio, omit `--control-only`. Select capture explicitly when needed:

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
itself, while PipeWire can convert from its graph format. Runtime capture
errors are shown in the GUI; restart capture after repairing the input device.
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
mode, device effect, solid color, visualization selection and frequency bounds
are saved there, or back to the explicitly selected file. Writes use a temporary
file, fsync and atomic rename. Audio backend/device selection is a CLI override.

## ESP32-C3

The firmware is a separate Cargo workspace with its own lockfile and pinned
nightly toolchain. Build from its directory so its target and build-std settings
are applied:

```sh
cd sonolux-esp
SSID='your-network' PASSWORD='your-password' cargo build --locked --release
# With the intended ESP32-C3 attached, explicitly flash/run:
SSID='your-network' PASSWORD='your-password' cargo run --locked --release
```

The runner uses probe-rs. Wi-Fi credentials are compiled into the image; do not
commit them. SSID must contain 1–32 bytes; a WPA2 password must contain 8–63 bytes.
An empty password selects an open network. Invalid settings are diagnosed over
RTT; LED initialization and clearing happen without waiting for DHCP.

LED data uses GPIO4 (SPI2 MOSI), GRB ordering, 3.2 MHz SPI and one full-frame DMA
buffer. The driver sends 480 pixels: 5760 encoded bytes plus 140 reset bytes
(14.75 ms on the wire, theoretical maximum 67 FPS). Effects use the negotiated
active length; unused capacity is black. Verify voltage levels, common ground,
power supply and physical timing for your actual strip.

## Protocol and lifecycle

Protocol v2 currently supports IPv4 and uses Ergot topics `sonolux/v2/request` and `sonolux/v2/status`.
Update host, simulator and firmware together; v1 devices cannot complete the
new handshake. All commands and frames use one request topic, a random session
identifier and wrapping sequence number. Controls carry complete desired state
and are acknowledged after LED output succeeds. Lost acknowledgements are
retried up to five times, 200 ms apart. Duplicate controls are idempotent;
stale packets cannot restore a stream after Stop. Pixel frames are not retried.

A full 480-pixel request with maximum serial numbers occupies **1471 bytes**,
including the Ergot header, within the 1472-byte IPv4 UDP payload limit. Messages
with malformed lengths or unsupported pixel counts are rejected. Each device
has one session owner. Heartbeats run every 500 ms; after 3 seconds without valid
session traffic the device clears output and releases ownership. Streaming
output is cleared after 1 second without fresh frames. Disconnect and GUI close
request an immediate stop/release. mDNS advertises protocol v2, probes a name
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
power or dB. Adaptive peak gain and temporal smoothing follow; plots use the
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
cd sonolux-esp
cargo fmt --all -- --check
cargo clippy --locked --release -- -D warnings
cargo build --locked --release
cargo audit
```

CI builds both workspaces and runs desktop regression tests. Tests cover SPI
bytes, effect timing/length, DSP validation and silence, PCM loss, state ordering,
UDP handshake/reconnect, lost acknowledgements, delayed frames after Stop and the
maximum serialized frame. CI does not flash a device or prove hardware timing.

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
HAL releases otherwise require incompatible HAL ranges. Ergot is locked to
`5a5fab8234339ecdc252e18c41ef2676bd6bb091`. Keep each family coherent when updating.
Some upstream transitive dependencies remain on older majors. In the ESP lockfile,
`crypto-common 0.1.7` pins `generic-array =0.14.7`, and `ccm 0.4.4` pins
`subtle =2.4`; Cargo cannot update those independently without changing upstream
requirements. The September 2026
RustSec audit found no known vulnerabilities, with maintenance notices for
`atomic-polyfill` (postcard/heapless), `ttf-parser` (desktop window decorations)
and `paste` (ESP/RISC-V). These notices are not suppressed in the audit output.
