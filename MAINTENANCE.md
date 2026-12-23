# Maintenance checklist

Work based on the September 2026 review. Hardware validation is tracked separately from code and host tests.

- [x] Update all direct dependencies, including breaking releases, and refresh both lockfiles.
- [x] Correct WS2812 capacity, DMA frame size, and add mock SPI regression coverage.
- [x] Unify transport limits and test maximum serialized frames.
- [x] Separate physical pixel count from buffer capacity and make effects time based.
- [x] Make brightness changes dirty; preserve pending output after write failures; validate pixel data.
- [x] Add authoritative desired/applied state, handshake, status, retries, sessions, and ordering.
- [x] Preserve settings across reconnects and reject stale streaming frames after Stop.
- [x] Deliver GUI commands reliably and propagate worker errors/shutdown.
- [x] Fix mDNS responder filtering, unique identities, discovery cleanup, and DHCP changes.
- [x] Preserve continuous PCM, reset on overrun, process silence, and remove callback allocations.
- [x] Validate live DSP parameters, bound allocations, and expose real mel band centers.
- [x] Fix minimal Energy output, scheduler overruns, and document DSP normalization.
- [x] Add usable audio backend/device selection, prefer native PipeWire, and retain ALSA fallback.
- [x] Fix GUI scrolling, duplicate selectors, state synchronization, slider debounce, and repaint costs.
- [x] Share simulator/device state handling; configure simulator size/port and lifecycle.
- [x] Persist documented settings atomically and document network trust and stream timeout policy.
- [x] Add startup diagnostics, README, CI for both workspaces, and integration tests.
- [x] Run final workspace tests, Clippy, formatting, firmware build, and dependency audit.
- [ ] Hardware: verify SPI timing, physical strip, and DHCP reconnect with the device.

## December 2026 review

- [x] Treat xruns and default-device changes as non-fatal; restart capture after real failures and log their cause.
- [x] Move the device connection to its own thread: automatic reconnect, `NoSession`/`Busy` answers, frames continue while an acknowledgement is lost (protocol v3).
- [x] Restart the firmware after a panic and on a hung LED loop (RTC watchdog).
- [x] Standalone effects that outlive the host and a power cycle; power-fail-safe settings storage.
- [x] Wi-Fi setup over USB instead of rebuilding the firmware.
- [x] GUI: audio input selection, list of discovered devices with their ports, colors for device effects.
- [x] Energy follows loudness; request audio buffers that match the configured FPS; one silence threshold default; reject unknown effect names.
- [x] Debounced settings writes on a separate thread.
- [x] Pin Rust and the Ergot revision, add a Nix dev shell, licenses, and the `domain`/`url` security updates.
- [ ] Hardware: flash writes while Wi-Fi is active, USB setup, watchdog and panic restarts, standalone resume after a power cycle.

Checked on the desktop: unit and UDP integration tests, the live PipeWire loopback test, and the real GUI
against the simulator in an isolated session. The firmware is only compiled and linted; its state machine,
storage format and setup protocol are covered by host tests with a simulated flash.

## Validation on 2026-09-10

- Desktop: 27 tests passed; two opt-in live audio tests are ignored by the standard suite and were run separately.
- Both workspaces: rustfmt and Clippy with warnings denied passed; ESP32-C3 release firmware linked successfully.
- Actual UDP tests: 1471-byte maximum Ergot frame, handshake, unreachable peer, reconnect, lost acknowledgement, brightness without a new frame, delayed frame after Stop.
- Headless egui: full and control-only panels stay within a 300 px viewport and expose overflowing content through scrolling.
- Dependency check: latest direct registry releases, coherent pinned ESP source family, both lockfiles refreshed (upstream exact pins documented in README); cargo-machete reports no unused dependencies.
- RustSec: zero known vulnerabilities. Maintenance notices remain in upstream transitive dependencies; see README.
- CI installs PipeWire/libclang development packages in place of JACK; live audio tests remain opt-in because they need a running user session.
- Native PipeWire enabled in CPAL 0.18.2; JACK removed from the dependency graph, ALSA retained. Stereo f32 capture preferred.
- Live default-input capture passed using the existing desktop session (`XDG_RUNTIME_DIR=/run/user/1000`): PipeWire, 48 kHz, stereo f32; 47,104 mono samples, RMS 0.00902683, peak 0.04524642. The earlier missing-session environment failure is superseded by this check.
- Real PipeWire loopback and sink-monitor capture passed: 538,112 mono samples without overruns, tones at 674.6/2864.6/7615.2 Hz, expected downmix RMS about 0.21213. All measured tone frames peaked in the expected mel band (within one bin); Spectrum/Energy/Scroll were nonblack, mirrored and changed with frequency. Silence settled to zero PCM, negligible mel energy and black output. Fixture nodes are temporary and do not route to physical speakers.
- No ESP32 was flashed. Physical LED timing, power, radio behavior and DHCP recovery still require the intended board and strip. The example remains configured for 60 LEDs.

## Review traceability

| Review items | Implementation and coverage |
| --- | --- |
| 1–3 | Shared capacity/MTU, complete DMA frame, active pixel count; mock SPI and real UDP frame-size tests |
| 4–6 | Parsed mDNS queries, probing/conflict handling, IP change restarts, discovery shutdown guard |
| 7–10 | Shared session state machine, applied acknowledgements/retries, complete desired state, serial ordering, reliable GUI events and command coalescing |
| 11 | Lock-free PCM buffer, explicit overrun reset, continuous silence processing; PCM and DSP tests |
| 12–15 | Scroll area, validated/debounced sliders, single effect selector, true mel center frequencies; headless layout test |
| 16 | Explicit backend/name/index selection, native PipeWire preferred with ALSA fallback; default capture and isolated live source/monitor-to-FFT-to-effects tests passed |
| 17–18 | Time-based local effect implementations and corrected minimal Energy output; regression tests |
| Additional recommendations | Shared Mode, dirty/retry writes, strict frame lengths, skipped/counted overruns, bounded DSP memory, lifecycle timeouts, event-driven repaint, simulator CLI/status, atomic settings, startup diagnostics, README and CI |
