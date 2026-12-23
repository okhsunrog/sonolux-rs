//! Small power-fail-safe settings storage on NOR flash.
//!
//! Every slot owns two sectors. A save goes to the sector that does not hold the
//! newest record, so losing power at any point leaves the previous value intact.
use embedded_storage::nor_flash::NorFlash;
use serde::{Serialize, de::DeserializeOwned};
use sonolux_shared::protocol::newer;

#[derive(Debug, Clone, Copy)]
pub struct Slot {
    index: u32,
    /// Records in another format are ignored rather than misread.
    format: u32,
}
impl Slot {
    /// Standalone LED state. Its layout follows the wire protocol.
    pub const STATE: Self = Self {
        index: 0,
        format: sonolux_shared::protocol::VERSION as u32,
    };
    /// Wi-Fi credentials. Independent of the wire protocol, so they survive its updates.
    pub const WIFI: Self = Self {
        index: 1,
        format: 1,
    };
}
/// Sectors used by all slots, from the start of the given flash region.
pub const SECTORS: u32 = 4;

const MAGIC: u32 = u32::from_le_bytes(*b"SNLX");
const HEADER: usize = 20;
const RECORD: usize = 256;

/// Aligned for flash drivers that need word access.
#[repr(align(4))]
struct Record([u8; RECORD]);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum StoreError {
    /// The value does not fit into one record.
    TooLarge,
    Flash,
    /// Data read back differs from what was written.
    Verify,
}

/// Read the newest valid value. Blank, damaged and foreign data count as absent.
pub fn load<T: DeserializeOwned, F: NorFlash>(flash: &mut F, slot: Slot) -> Option<T> {
    let (_, _, record) = newest(flash, slot)?;
    postcard::from_bytes(payload(&record)?).ok()
}

pub fn save<T: Serialize, F: NorFlash>(
    flash: &mut F,
    slot: Slot,
    value: &T,
) -> Result<(), StoreError> {
    let (sector, generation) = match newest(flash, slot) {
        Some((sector, generation, _)) => (sector ^ 1, generation.wrapping_add(1)),
        None => (0, 0),
    };
    let mut record = Record([0; RECORD]);
    let len = postcard::to_slice(value, &mut record.0[HEADER..])
        .map_err(|_| StoreError::TooLarge)?
        .len();
    for (i, word) in [MAGIC, slot.format, generation, len as u32]
        .into_iter()
        .enumerate()
    {
        record.0[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
    }
    let checksum = checksum(&record, len);
    record.0[16..20].copy_from_slice(&checksum.to_le_bytes());

    let sector_size = F::ERASE_SIZE as u32;
    let offset = (slot.index * 2 + sector) * sector_size;
    flash
        .erase(offset, offset + sector_size)
        .map_err(|_| StoreError::Flash)?;
    flash
        .write(offset, &record.0)
        .map_err(|_| StoreError::Flash)?;
    let mut written = Record([0; RECORD]);
    flash
        .read(offset, &mut written.0)
        .map_err(|_| StoreError::Flash)?;
    if written.0 == record.0 {
        Ok(())
    } else {
        Err(StoreError::Verify)
    }
}

fn newest<F: NorFlash>(flash: &mut F, slot: Slot) -> Option<(u32, u32, Record)> {
    let mut best: Option<(u32, u32, Record)> = None;
    for sector in 0..2 {
        let mut record = Record([0; RECORD]);
        let offset = (slot.index * 2 + sector) * F::ERASE_SIZE as u32;
        if flash.read(offset, &mut record.0).is_err()
            || word(&record, 0) != MAGIC
            || word(&record, 1) != slot.format
            || payload(&record).is_none()
        {
            continue;
        }
        let generation = word(&record, 2);
        if best
            .as_ref()
            .is_none_or(|(_, current, _)| newer(generation, *current))
        {
            best = Some((sector, generation, record));
        }
    }
    best
}

fn word(record: &Record, index: usize) -> u32 {
    let bytes = &record.0[index * 4..index * 4 + 4];
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

fn payload(record: &Record) -> Option<&[u8]> {
    let len = word(record, 3) as usize;
    let bytes = record.0[HEADER..].get(..len)?;
    (checksum(record, len) == word(record, 4)).then_some(bytes)
}

fn checksum(record: &Record, len: usize) -> u32 {
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(&record.0[..16]);
    hasher.update(&record.0[HEADER..HEADER + len]);
    hasher.finalize()
}

#[cfg(test)]
mod tests {
    use super::*;
    use embedded_storage::nor_flash::{
        ErrorType, NorFlashError, NorFlashErrorKind, ReadNorFlash, check_erase, check_read,
        check_write,
    };
    use sonolux_shared::{Mode, protocol::State, setup::WifiCredentials};

    #[derive(Debug)]
    struct Fault;
    impl NorFlashError for Fault {
        fn kind(&self) -> NorFlashErrorKind {
            NorFlashErrorKind::Other
        }
    }
    impl From<NorFlashErrorKind> for Fault {
        fn from(_: NorFlashErrorKind) -> Self {
            Self
        }
    }
    /// NOR semantics: erase sets bits, writes only clear them. `budget` is the
    /// number of bytes that can still be written before the power fails.
    struct Flash {
        data: Vec<u8>,
        budget: usize,
    }
    impl Flash {
        fn new() -> Self {
            Self {
                data: vec![0xff; 4096 * SECTORS as usize],
                budget: usize::MAX,
            }
        }
    }
    impl ErrorType for Flash {
        type Error = Fault;
    }
    impl ReadNorFlash for Flash {
        const READ_SIZE: usize = 4;
        fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), Fault> {
            check_read(self, offset, bytes.len())?;
            bytes.copy_from_slice(&self.data[offset as usize..][..bytes.len()]);
            Ok(())
        }
        fn capacity(&self) -> usize {
            self.data.len()
        }
    }
    impl NorFlash for Flash {
        const WRITE_SIZE: usize = 4;
        const ERASE_SIZE: usize = 4096;
        fn erase(&mut self, from: u32, to: u32) -> Result<(), Fault> {
            check_erase(self, from, to)?;
            self.data[from as usize..to as usize].fill(0xff);
            Ok(())
        }
        fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), Fault> {
            check_write(self, offset, bytes.len())?;
            let done = bytes.len().min(self.budget);
            self.budget -= done;
            for (cell, byte) in self.data[offset as usize..].iter_mut().zip(&bytes[..done]) {
                *cell &= byte;
            }
            if done == bytes.len() {
                Ok(())
            } else {
                Err(Fault)
            }
        }
    }
    fn state(brightness: u8) -> Option<State> {
        Some(State {
            mode: Mode::Effect,
            brightness,
            standalone: true,
            ..State::default()
        })
    }

    #[test]
    fn slots_are_independent_and_updates_replace_values() {
        let mut flash = Flash::new();
        assert_eq!(load::<Option<State>, _>(&mut flash, Slot::STATE), None);
        let wifi = WifiCredentials::new(&"s".repeat(32), &"p".repeat(63)).unwrap();
        save(&mut flash, Slot::WIFI, &Some(wifi.clone())).unwrap();
        for brightness in 0..10 {
            save(&mut flash, Slot::STATE, &state(brightness)).unwrap();
            assert_eq!(load(&mut flash, Slot::STATE), Some(state(brightness)));
        }
        assert_eq!(load(&mut flash, Slot::WIFI), Some(Some(wifi)));
        save(&mut flash, Slot::STATE, &None::<State>).unwrap();
        assert_eq!(load(&mut flash, Slot::STATE), Some(None::<State>));
    }

    #[test]
    fn power_loss_at_any_byte_keeps_the_previous_value() {
        for budget in 0..RECORD {
            let mut flash = Flash::new();
            save(&mut flash, Slot::STATE, &state(1)).unwrap();
            save(&mut flash, Slot::STATE, &state(2)).unwrap();
            flash.budget = budget;
            let result = save(&mut flash, Slot::STATE, &state(3));
            let loaded = load::<Option<State>, _>(&mut flash, Slot::STATE).unwrap();
            // Once the payload is complete, only unused padding can be missing.
            assert!(loaded == state(2) || loaded == state(3), "budget {budget}");
            assert_eq!(result, Err(StoreError::Flash));
            flash.budget = usize::MAX;
            save(&mut flash, Slot::STATE, &state(4)).unwrap();
            assert_eq!(load(&mut flash, Slot::STATE), Some(state(4)));
        }
    }

    #[test]
    fn foreign_and_damaged_data_is_ignored() {
        let mut flash = Flash::new();
        flash.data.fill(0x5a);
        assert_eq!(load::<Option<State>, _>(&mut flash, Slot::STATE), None);
        save(&mut flash, Slot::STATE, &state(1)).unwrap();
        let other_format = Slot {
            format: Slot::STATE.format + 1,
            ..Slot::STATE
        };
        assert_eq!(load::<Option<State>, _>(&mut flash, other_format), None);
        flash.data[HEADER] ^= 1;
        assert_eq!(load::<Option<State>, _>(&mut flash, Slot::STATE), None);
        let oversized = [0u32; 256];
        assert_eq!(
            save(&mut flash, Slot::STATE, &oversized.as_slice()),
            Err(StoreError::TooLarge)
        );
    }
}
