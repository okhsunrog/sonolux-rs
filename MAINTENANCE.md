# Maintenance checklist

Work based on the September 2026 review. Hardware validation is tracked separately from code and host tests.

- [ ] Update all direct dependencies, including breaking releases, and refresh both lockfiles.
- [ ] Correct WS2812 capacity, DMA frame size, and add mock SPI regression coverage.
- [ ] Unify transport limits and test maximum serialized frames.
- [ ] Separate physical pixel count from buffer capacity and make effects time based.
- [ ] Make brightness changes dirty; preserve pending output after write failures; validate pixel data.
- [ ] Add authoritative desired/applied state, handshake, status, retries, sessions, and ordering.
- [ ] Preserve settings across reconnects and reject stale streaming frames after Stop.
- [ ] Deliver GUI commands reliably and propagate worker errors/shutdown.
- [ ] Fix mDNS responder filtering, unique identities, discovery cleanup, and DHCP changes.
- [ ] Preserve continuous PCM, reset on overrun, process silence, and remove callback allocations.
- [ ] Validate live DSP parameters, bound allocations, and expose real mel band centers.
- [ ] Fix minimal Energy output, scheduler overruns, and document DSP normalization.
- [ ] Add usable audio backend/device selection and actual JACK fallback.
- [ ] Fix GUI scrolling, duplicate selectors, state synchronization, slider debounce, and repaint costs.
- [ ] Share simulator/device state handling; configure simulator size/port and lifecycle.
- [ ] Persist documented settings atomically and document network trust and stream timeout policy.
- [ ] Add startup diagnostics, README, CI for both workspaces, and integration tests.
- [ ] Run final workspace tests, Clippy, formatting, firmware build, and dependency audit.
- [ ] Hardware: verify SPI timing, physical strip, audio capture, and DHCP reconnect with the device.
