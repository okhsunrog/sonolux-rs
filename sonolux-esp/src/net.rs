use crate::storage::Storage;
use defmt::{info, warn};
use embassy_net::Runner;
use embassy_time::{Duration, Timer};
use sonolux_runtime::store::Slot;
use sonolux_shared::setup::{WifiCredentials, WifiSource};

/// Stored credentials win over the ones compiled into the firmware.
pub fn credentials(storage: &mut Storage) -> (WifiSource, Option<WifiCredentials>) {
    if let Some(stored) = storage
        .load::<Option<WifiCredentials>>(Slot::WIFI)
        .flatten()
        .filter(|stored| stored.validate().is_ok())
    {
        return (WifiSource::Stored, Some(stored));
    }
    let ssid = option_env!("SSID").unwrap_or("");
    if ssid.is_empty() {
        warn!("Wi-Fi is not configured: connect USB and run `sonolux-host wifi --ssid NAME`");
        return (WifiSource::Missing, None);
    }
    match WifiCredentials::new(ssid, option_env!("PASSWORD").unwrap_or("")) {
        Ok(built_in) => (WifiSource::Firmware, Some(built_in)),
        Err(error) => {
            warn!(
                "Invalid Wi-Fi build settings: {}",
                defmt::Display2Format(&error)
            );
            (WifiSource::Missing, None)
        }
    }
}

#[embassy_executor::task]
pub async fn connection(
    mut controller: esp_radio::wifi::WifiController<'static>,
    credentials: WifiCredentials,
) {
    use esp_radio::wifi::{AuthenticationMethodConfig, Config, sta::StationConfig};

    info!("Connecting to Wi-Fi network {}", credentials.ssid());
    let password = credentials.password();
    let authentication = if password.is_empty() {
        AuthenticationMethodConfig::Open
    } else {
        AuthenticationMethodConfig::Wpa2Personal(password.try_into().expect("validated password"))
    };
    let config = Config::Station(
        StationConfig::default()
            .with_ssid(credentials.ssid().try_into().expect("validated SSID"))
            .with_authentication(authentication),
    );

    loop {
        match controller.set_config(&config) {
            Ok(()) => break,
            Err(error) => {
                warn!(
                    "Wifi configuration failed: {:?}, retry in 5s",
                    defmt::Debug2Format(&error)
                );
                Timer::after(Duration::from_secs(5)).await;
            }
        }
    }

    loop {
        if controller.is_connected() {
            info!("Wifi connected");
            if let Err(error) = controller.wait_for_disconnect_async().await {
                warn!(
                    "Wifi disconnect wait failed: {:?}",
                    defmt::Debug2Format(&error)
                );
            }
            warn!("Wifi disconnected, retry in 5s");
            Timer::after(Duration::from_secs(5)).await;
        }

        info!("About to connect...");
        if controller.connect_async().await.is_ok() {
            info!("Wifi connected");
        } else {
            warn!("Wifi connect failed, retry in 5s");
            Timer::after(Duration::from_secs(5)).await;
        }
    }
}

#[embassy_executor::task]
pub async fn net_task(mut runner: Runner<'static, esp_radio::wifi::Interface>) {
    runner.run().await;
}
