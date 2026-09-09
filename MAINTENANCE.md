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
- [x] Add usable audio backend/device selection and actual JACK fallback.
- [x] Fix GUI scrolling, duplicate selectors, state synchronization, slider debounce, and repaint costs.
- [x] Share simulator/device state handling; configure simulator size/port and lifecycle.
- [x] Persist documented settings atomically and document network trust and stream timeout policy.
- [x] Add startup diagnostics, README, CI for both workspaces, and integration tests.
- [x] Run final workspace tests, Clippy, formatting, firmware build, and dependency audit.
- [ ] Hardware: verify SPI timing, physical strip, audio capture, and DHCP reconnect with the device.

## Validation on 2026-09-10

- Desktop: 27 tests passed; one opt-in audio hardware test ignored by the standard suite.
- Both workspaces: rustfmt and Clippy with warnings denied passed; ESP32-C3 release firmware linked successfully.
- Actual UDP tests: 1471-byte maximum Ergot frame, handshake, unreachable peer, reconnect, lost acknowledgement, brightness without a new frame, delayed frame after Stop.
- Headless egui: full and control-only panels stay within a 300 px viewport and expose overflowing content through scrolling.
- Dependency check: latest direct registry releases, coherent pinned ESP source family, both lockfiles refreshed (upstream exact pins documented in README); cargo-machete reports no unused dependencies.
- RustSec: zero known vulnerabilities. Maintenance notices remain in upstream transitive dependencies; see README.
- CI workflow added; no remote CI run or publication performed.
- Live audio enumeration worked. The explicit capture check could not open input: JACK had no default input; ALSA returned Host is down. Live capture is therefore unverified.
- No ESP32 was flashed. Physical LED timing, power, radio behavior and DHCP recovery still require the intended board and strip. The example remains configured for 60 LEDs.

## Review traceability

| Review items | Implementation and coverage |
| --- | --- |
| 1–3 | Shared capacity/MTU, complete DMA frame, active pixel count; mock SPI and real UDP frame-size tests |
| 4–6 | Parsed mDNS queries, probing/conflict handling, IP change restarts, discovery shutdown guard |
| 7–10 | Shared session state machine, applied acknowledgements/retries, complete desired state, serial ordering, reliable GUI events and command coalescing |
| 11 | Lock-free PCM buffer, explicit overrun reset, continuous silence processing; PCM and DSP tests |
| 12–15 | Scroll area, validated/debounced sliders, single effect selector, true mel center frequencies; headless layout test |
| 16 | Explicit backend/name/index selection and real open/play fallback; environment failure verified |
| 17–18 | Time-based local effect implementations and corrected minimal Energy output; regression tests |
| Additional recommendations | Shared Mode, dirty/retry writes, strict frame lengths, skipped/counted overruns, bounded DSP memory, lifecycle timeouts, event-driven repaint, simulator CLI/status, atomic settings, startup diagnostics, README and CI |
