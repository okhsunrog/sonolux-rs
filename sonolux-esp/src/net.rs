use defmt::{info, warn};
use embassy_net::Runner;
use embassy_time::{Duration, Timer};

#[embassy_executor::task]
pub async fn connection(mut controller: esp_radio::wifi::WifiController<'static>) {
    use esp_radio::wifi::{ClientConfig, ModeConfig, WifiEvent, WifiStaState};
    info!("start connection task");
    loop {
        if esp_radio::wifi::sta_state() == WifiStaState::Connected {
            controller.wait_for_event(WifiEvent::StaDisconnected).await;
            Timer::after(Duration::from_millis(5000)).await;
        }
        if !matches!(controller.is_started(), Ok(true)) {
            let ssid_str = option_env!("SSID").unwrap_or("");
            let password_str = option_env!("PASSWORD").unwrap_or("");
            let client_config = ModeConfig::Client(
                ClientConfig::default()
                    .with_ssid(ssid_str.into())
                    .with_password(password_str.into()),
            );
            controller.set_config(&client_config).ok();
            info!("Starting wifi");
            controller.start_async().await.ok();
            info!("Wifi started");
        }
        info!("About to connect...");
        if controller.connect_async().await.is_ok() {
            info!("Wifi connected");
        } else {
            warn!("Wifi connect failed, retry in 5s");
            Timer::after(Duration::from_millis(5000)).await;
        }
    }
}

#[embassy_executor::task]
pub async fn net_task(mut runner: Runner<'static, esp_radio::wifi::WifiDevice<'static>>) {
    runner.run().await;
}
