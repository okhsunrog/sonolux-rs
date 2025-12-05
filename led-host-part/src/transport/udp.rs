use std::net::IpAddr;
use std::sync::Arc;

use anyhow::{Context, Result};
use ergot::interface_manager::profiles::direct_edge::tokio_udp::InterfaceKind;
use ergot::toolkits::tokio_udp::{EdgeStack, new_controller_stack, new_std_queue, register_edge_interface};
use tokio::net::UdpSocket;
use tokio::runtime::Runtime;

use led_shared::{
    DeviceConfig, Effect, SetEffect, SetPixels, SetSolidColor, StopCommand,
    SetConfigTopic, SetEffectTopic, SetPixelsTopic, SetSolidColorTopic, StopTopic,
};

pub struct UdpSender {
    stack: EdgeStack,
    _runtime: Arc<Runtime>,
    n_pixels: usize,
}

impl UdpSender {
    pub fn new(ip: &IpAddr, port: u16, n_pixels: usize) -> Result<Self> {
        // Create a tokio runtime for ergot
        let runtime = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .context("failed to create tokio runtime")?,
        );

        let queue = new_std_queue(4096);
        let stack: EdgeStack = new_controller_stack(&queue, 1024);

        // Create and connect the UDP socket
        let target_addr = format!("{}:{}", ip, port);
        let stack_clone = stack.clone();
        let queue_clone = queue.clone();

        runtime.spawn(async move {
            let udp_socket = UdpSocket::bind("0.0.0.0:0").await.expect("bind udp socket");
            udp_socket.connect(&target_addr).await.expect("connect to target");

            if let Err(e) = register_edge_interface(&stack_clone, udp_socket, &queue_clone, InterfaceKind::Controller).await {
                tracing::error!(?e, "failed to register ergot interface");
            }
        });

        // Give the async task time to set up
        std::thread::sleep(std::time::Duration::from_millis(100));

        Ok(Self {
            stack,
            _runtime: runtime,
            n_pixels,
        })
    }

    pub fn set_target(&mut self, ip: &IpAddr, port: u16) {
        // For ergot, we need to re-establish the connection with a new socket
        // This is a simplified approach - in production you might want to
        // properly tear down and recreate the interface
        let target_addr = format!("{}:{}", ip, port);
        let stack = self.stack.clone();
        let queue = new_std_queue(4096);

        self._runtime.spawn(async move {
            let udp_socket = UdpSocket::bind("0.0.0.0:0").await.expect("bind udp socket");
            udp_socket.connect(&target_addr).await.expect("connect to target");

            if let Err(e) = register_edge_interface(&stack, udp_socket, &queue, InterfaceKind::Controller).await {
                tracing::error!(?e, "failed to register ergot interface");
            }
        });
    }

    /// Send pixel data
    pub fn send_full(&mut self, frame_id: u32, rgb: &[[u8; 3]], encoding_grb: bool) -> Result<()> {
        assert_eq!(rgb.len(), self.n_pixels);

        // Capacity check to avoid silent truncation
        let bytes_needed = 3 * rgb.len();
        if bytes_needed > led_shared::MAX_PIXEL_BYTES {
            anyhow::bail!(
                "pixel payload too large: need {} bytes, max {}",
                bytes_needed,
                led_shared::MAX_PIXEL_BYTES
            );
        }

        let mut pixels: heapless::Vec<u8, { led_shared::MAX_PIXEL_BYTES }> = heapless::Vec::new();
        pixels.resize(bytes_needed, 0).ok();
        if encoding_grb {
            for (i, px) in rgb.iter().enumerate() {
                let off = i * 3;
                pixels[off] = px[1];
                pixels[off + 1] = px[0];
                pixels[off + 2] = px[2];
            }
        } else {
            for (i, px) in rgb.iter().enumerate() {
                let off = i * 3;
                pixels[off] = px[0];
                pixels[off + 1] = px[1];
                pixels[off + 2] = px[2];
            }
        }

        let msg = SetPixels { frame_id, pixels };
        self.stack
            .topics()
            .broadcast::<SetPixelsTopic>(&msg, None)
            .map_err(|e| anyhow::anyhow!("failed to broadcast pixels: {:?}", e))
    }

    pub fn send_effect(&mut self, effect: Effect) -> Result<()> {
        let msg = SetEffect { effect };
        self.stack
            .topics()
            .broadcast::<SetEffectTopic>(&msg, None)
            .map_err(|e| anyhow::anyhow!("failed to broadcast effect: {:?}", e))
    }

    pub fn send_solid_color(&mut self, rgb: [u8; 3]) -> Result<()> {
        let msg = SetSolidColor {
            r: rgb[0],
            g: rgb[1],
            b: rgb[2],
        };
        self.stack
            .topics()
            .broadcast::<SetSolidColorTopic>(&msg, None)
            .map_err(|e| anyhow::anyhow!("failed to broadcast solid color: {:?}", e))
    }

    pub fn send_config(&mut self, cfg: DeviceConfig) -> Result<()> {
        self.stack
            .topics()
            .broadcast::<SetConfigTopic>(&cfg, None)
            .map_err(|e| anyhow::anyhow!("failed to broadcast config: {:?}", e))
    }

    pub fn send_stop(&mut self) -> Result<()> {
        let msg = StopCommand;
        self.stack
            .topics()
            .broadcast::<StopTopic>(&msg, None)
            .map_err(|e| anyhow::anyhow!("failed to broadcast stop: {:?}", e))
    }
}
