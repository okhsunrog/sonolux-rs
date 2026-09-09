use defmt::{info, warn};
use embassy_net::Runner;
use embassy_time::{Duration, Timer};

#[embassy_executor::task]
pub async fn connection(mut controller: esp_radio::wifi::WifiController<'static>) {
    use esp_radio::wifi::{AuthenticationMethodConfig, Config, sta::StationConfig};

    info!("start connection task");
    let ssid = option_env!("SSID").unwrap_or("");
    let password = option_env!("PASSWORD").unwrap_or("");
    if ssid.is_empty()
        || ssid.len() > 32
        || (!password.is_empty() && !(8..=63).contains(&password.len()))
    {
        warn!(
            "Invalid Wi-Fi build settings: provide SSID (1..32 bytes) and PASSWORD (8..63 bytes, or empty for open Wi-Fi)"
        );
        return;
    }
    let authentication = if password.is_empty() {
        AuthenticationMethodConfig::Open
    } else {
        AuthenticationMethodConfig::Wpa2Personal(password.try_into().expect("validated password"))
    };
    let config = Config::Station(
        StationConfig::default()
            .with_ssid(ssid.try_into().expect("validated SSID"))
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
