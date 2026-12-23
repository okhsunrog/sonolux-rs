//! Wi-Fi setup over the built-in USB serial port (`sonolux-host wifi`).
use crate::storage::SharedStorage;
use defmt::{info, warn};
use embassy_time::{Duration, Timer, with_timeout};
use embedded_io_async::{Read, Write};
use esp_hal::usb::usb_serial_jtag::UsbSerialJtag;
use sonolux_runtime::store::Slot;
use sonolux_shared::setup::{
    FrameDecoder, MAX_FRAME, SetupReply, SetupRequest, WifiCredentials, WifiSource, encode,
};

#[embassy_executor::task]
pub async fn setup_task(
    usb: esp_hal::peripherals::USB_DEVICE<'static>,
    storage: &'static SharedStorage,
    source: WifiSource,
) {
    let mut serial = UsbSerialJtag::new(usb).into_async();
    let mut decoder = FrameDecoder::new();
    let mut input = [0; 64];
    loop {
        let Ok(n) = serial.read(&mut input).await;
        for byte in &input[..n] {
            let Some(request) = decoder.push(*byte) else {
                continue;
            };
            let reply = match request {
                SetupRequest::Info => SetupReply::info(source),
                SetupRequest::SetWifi(credentials) if credentials.validate().is_err() => {
                    SetupReply::Invalid
                }
                SetupRequest::SetWifi(credentials) => store(storage, Some(credentials)).await,
                SetupRequest::ClearWifi => store(storage, None).await,
            };
            let mut buffer = [0; MAX_FRAME];
            if let Ok(frame) = encode(&reply, &mut buffer) {
                // The write blocks when nobody reads the port any more.
                let sent = with_timeout(Duration::from_secs(1), async {
                    serial.write_all(frame).await?;
                    serial.flush().await
                });
                if !matches!(sent.await, Ok(Ok(()))) {
                    warn!("USB setup reply was not delivered");
                }
            }
            if reply == SetupReply::Saved {
                info!("Wi-Fi settings changed, restarting");
                // Let the USB host collect the reply first.
                Timer::after_millis(300).await;
                esp_hal::system::software_reset();
            }
        }
    }
}

async fn store(storage: &SharedStorage, credentials: Option<WifiCredentials>) -> SetupReply {
    match storage.lock().await.save(Slot::WIFI, &credentials) {
        Ok(()) => SetupReply::Saved,
        Err(error) => {
            warn!("Cannot store Wi-Fi settings: {}", error);
            SetupReply::StorageFailed
        }
    }
}
