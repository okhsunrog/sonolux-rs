//! `sonolux-host wifi`: configure a device's network over its USB port.
use crate::config::WifiArgs;
use anyhow::{Context, Result, bail};
use serialport::{SerialPortType, available_ports};
use sonolux_shared::setup::*;
use std::{
    io::{ErrorKind, Read, Write},
    time::{Duration, Instant},
};

const PASSWORD_VARIABLE: &str = "SONOLUX_WIFI_PASSWORD";
/// Opening the port may restart the board, so early requests can be lost.
const TIMEOUT: Duration = Duration::from_secs(10);
const RETRY: Duration = Duration::from_millis(500);

pub fn run(args: &WifiArgs) -> Result<()> {
    // Validate everything before touching the device.
    let request = match (&args.ssid, args.clear) {
        (Some(ssid), _) => {
            let password = match std::env::var(PASSWORD_VARIABLE) {
                Ok(password) => password,
                Err(_) => rpassword::prompt_password(format!(
                    "Password for \"{ssid}\" (empty for open Wi-Fi): "
                ))
                .context("read password")?,
            };
            Some(SetupRequest::SetWifi(WifiCredentials::new(
                ssid, &password,
            )?))
        }
        (None, true) => Some(SetupRequest::ClearWifi),
        (None, false) => None,
    };
    let name = match &args.port {
        Some(port) => port.clone(),
        None => detect_port()?,
    };
    let mut port = serialport::new(&name, 115_200)
        .timeout(Duration::from_millis(50))
        .open()
        .with_context(|| format!("open {name}"))?;

    // Make sure that this really is a Sonolux device before sending a password.
    let SetupReply::Info { protocol, wifi } = exchange(&mut port, &SetupRequest::Info)
        .with_context(|| format!("no Sonolux firmware answers on {name}"))?
    else {
        bail!("unexpected answer on {name}; is the firmware up to date?");
    };
    println!("Sonolux device on {name}, protocol v{protocol}");
    println!(
        "Wi-Fi: {}",
        match wifi {
            WifiSource::Missing => "not configured",
            WifiSource::Firmware => "network built into the firmware",
            WifiSource::Stored => "stored network",
        }
    );
    let Some(request) = request else {
        return Ok(());
    };
    match exchange(&mut port, &request)? {
        SetupReply::Saved => println!("Saved. The device is restarting with the new settings."),
        SetupReply::Invalid => bail!("device rejected the settings"),
        SetupReply::StorageFailed => bail!("device could not write its flash storage"),
        SetupReply::Info { .. } => bail!("unexpected answer from the device"),
    }
    Ok(())
}

fn detect_port() -> Result<String> {
    let mut ports: Vec<_> = available_ports()
        .context("list serial ports")?
        .into_iter()
        .filter(|port| {
            matches!(&port.port_type, SerialPortType::UsbPort(usb)
                if (usb.vid, usb.pid) == (USB_VENDOR, USB_PRODUCT))
        })
        .map(|port| port.port_name)
        .collect();
    match ports.len() {
        1 => Ok(ports.remove(0)),
        0 => bail!("no ESP32-C3 found on USB; connect it or pass --port"),
        _ => bail!(
            "several devices found, choose one with --port: {}",
            ports.join(", ")
        ),
    }
}

/// Send until answered. Every request is safe to repeat.
fn exchange(port: &mut (impl Read + Write + ?Sized), request: &SetupRequest) -> Result<SetupReply> {
    let mut buffer = [0; MAX_FRAME];
    let frame = encode(request, &mut buffer).context("encode request")?;
    let mut decoder = FrameDecoder::new();
    let deadline = Instant::now() + TIMEOUT;
    while Instant::now() < deadline {
        port.write_all(frame).context("write to the device")?;
        let retry = Instant::now() + RETRY;
        while Instant::now() < retry {
            let mut bytes = [0; 64];
            match port.read(&mut bytes) {
                Ok(n) => {
                    if let Some(reply) = bytes[..n].iter().find_map(|b| decoder.push(*b)) {
                        return Ok(reply);
                    }
                }
                Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
                Err(e) => return Err(e).context("read from the device"),
            }
        }
    }
    bail!("timed out")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// Loses the first request and prints boot text before answering the second.
    #[derive(Default)]
    struct Board {
        decoder: FrameDecoder,
        requests: Vec<SetupRequest>,
        output: VecDeque<u8>,
    }
    impl Write for Board {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            for byte in bytes {
                let Some(request) = self.decoder.push(*byte) else {
                    continue;
                };
                self.requests.push(request);
                if self.requests.len() == 2 {
                    let mut buffer = [0; MAX_FRAME];
                    self.output.extend(b"ESP-ROM:esp32c3-api1-20210207\r\n");
                    self.output
                        .extend(encode(&SetupReply::Saved, &mut buffer).unwrap());
                }
            }
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl Read for Board {
        fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
            if self.output.is_empty() {
                std::thread::sleep(Duration::from_millis(20));
                return Err(ErrorKind::TimedOut.into());
            }
            self.output.read(bytes)
        }
    }

    #[test]
    fn repeats_lost_requests_and_skips_boot_messages() {
        let mut board = Board::default();
        let request = SetupRequest::SetWifi(WifiCredentials::new("network", "password").unwrap());
        assert_eq!(exchange(&mut board, &request).unwrap(), SetupReply::Saved);
        assert_eq!(board.requests, [request.clone(), request]);
    }
}
