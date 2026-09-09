use embedded_hal_async::spi::SpiBus;

/// N is the pixel capacity, not the encoded byte capacity.
pub fn ws2812<S: SpiBus<u8>, const N: usize>(
    bus: S,
) -> ws2812_async::Ws2812<S, ws2812_async::Grb, N> {
    ws2812_async::Ws2812::new(bus)
}

#[cfg(test)]
mod tests {
    use super::*;
    use embedded_hal_async::spi::ErrorType;
    use smart_leds_trait::{RGB8, SmartLedsWriteAsync};
    use std::sync::{Arc, Mutex};
    struct Bus(Arc<Mutex<Vec<Vec<u8>>>>);
    impl ErrorType for Bus {
        type Error = core::convert::Infallible;
    }
    impl SpiBus for Bus {
        async fn read(&mut self, _: &mut [u8]) -> Result<(), Self::Error> {
            Ok(())
        }
        async fn write(&mut self, words: &[u8]) -> Result<(), Self::Error> {
            self.0.lock().unwrap().push(words.to_vec());
            Ok(())
        }
        async fn transfer(&mut self, _: &mut [u8], _: &[u8]) -> Result<(), Self::Error> {
            Ok(())
        }
        async fn transfer_in_place(&mut self, _: &mut [u8]) -> Result<(), Self::Error> {
            Ok(())
        }
        async fn flush(&mut self) -> Result<(), Self::Error> {
            Ok(())
        }
    }
    #[test]
    fn firmware_factory_encodes_only_twelve_bytes_per_pixel_in_grb_order() {
        let log = Arc::new(Mutex::new(vec![]));
        let mut strip = ws2812::<_, 480>(Bus(log.clone()));
        futures::executor::block_on(strip.write([RGB8::new(255, 0, 0); 480])).unwrap();
        let writes = log.lock().unwrap();
        assert_eq!(writes.iter().map(Vec::len).collect::<Vec<_>>(), [5760, 140]);
        assert_eq!(
            &writes[0][..12],
            &[
                0x88, 0x88, 0x88, 0x88, 0xee, 0xee, 0xee, 0xee, 0x88, 0x88, 0x88, 0x88
            ]
        );
        assert!(writes[1].iter().all(|&v| v == 0));
    }
}
