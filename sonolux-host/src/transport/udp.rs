use std::net::IpAddr;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use ergot::interface_manager::profiles::direct_edge::tokio_udp::InterfaceKind;
use ergot::interface_manager::utils::std::StdQueue;
use ergot::toolkits::tokio_udp::{
    EdgeStack, new_controller_stack, new_std_queue, register_edge_interface,
};
use tokio::net::UdpSocket;
use tokio::runtime::Runtime;
use tokio::sync::oneshot;

use sonolux_shared::{
    DeviceConfig, Effect, SetConfigTopic, SetEffect, SetEffectTopic, SetPixels, SetPixelsTopic,
    SetSolidColor, SetSolidColorTopic, StopCommand, StopTopic,
};

pub struct UdpSender {
    stack: EdgeStack,
    queue: StdQueue,
    runtime: Arc<Runtime>,
    n_pixels: usize,
}

impl UdpSender {
    pub fn new(ip: &IpAddr, port: u16, n_pixels: usize) -> Result<Self> {
        let runtime = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .context("failed to create tokio runtime")?,
        );

        let queue = new_std_queue(4096);
        let stack: EdgeStack = new_controller_stack(&queue, 1024);

        let target_addr = format!("{}:{}", ip, port);
        let stack_clone = stack.clone();
        let queue_clone = queue.clone();

        // Use a oneshot channel to wait for initialization
        let (tx, rx) = oneshot::channel();

        runtime.spawn(async move {
            let result = Self::setup_interface(&stack_clone, &queue_clone, &target_addr).await;
            let _ = tx.send(result);
        });

        // Block until interface is set up
        runtime.block_on(async {
            match rx.await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(e)) => Err(e),
                Err(_) => bail!("interface setup task cancelled"),
            }
        })?;

        Ok(Self {
            stack,
            queue,
            runtime,
            n_pixels,
        })
    }

    async fn setup_interface(stack: &EdgeStack, queue: &StdQueue, target_addr: &str) -> Result<()> {
        let udp_socket = UdpSocket::bind("0.0.0.0:0")
            .await
            .context("failed to bind UDP socket")?;

        udp_socket
            .connect(target_addr)
            .await
            .with_context(|| format!("failed to connect to {}", target_addr))?;

        register_edge_interface(stack, udp_socket, queue, InterfaceKind::Controller)
            .await
            .map_err(|e| anyhow::anyhow!("failed to register ergot interface: {:?}", e))?;

        Ok(())
    }

    /// Recreate the UDP sender with a new target.
    /// Returns a new UdpSender or an error.
    pub fn with_new_target(ip: &IpAddr, port: u16, n_pixels: usize) -> Result<Self> {
        Self::new(ip, port, n_pixels)
    }

    pub fn set_target(&mut self, ip: &IpAddr, port: u16) {
        // Recreate the sender with the new target
        match Self::with_new_target(ip, port, self.n_pixels) {
            Ok(new_sender) => {
                *self = new_sender;
                tracing::info!(%ip, port, "UDP target updated");
            }
            Err(e) => {
                tracing::error!(?e, "failed to set new target");
            }
        }
    }

    pub fn send_full(&mut self, frame_id: u32, rgb: &[[u8; 3]], encoding_grb: bool) -> Result<()> {
        if rgb.len() != self.n_pixels {
            bail!(
                "pixel count mismatch: got {}, expected {}",
                rgb.len(),
                self.n_pixels
            );
        }

        let bytes_needed = 3 * rgb.len();
        if bytes_needed > sonolux_shared::MAX_PIXEL_BYTES {
            bail!(
                "pixel payload too large: need {} bytes, max {}",
                bytes_needed,
                sonolux_shared::MAX_PIXEL_BYTES
            );
        }

        let mut pixels: heapless::Vec<u8, { sonolux_shared::MAX_PIXEL_BYTES }> =
            heapless::Vec::new();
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
