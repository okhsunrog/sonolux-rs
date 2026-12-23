//! Settings in the NVS partition.
//!
//! Nothing else uses it: the Wi-Fi driver runs with its own NVS support disabled.
//! The layout is private to Sonolux and not compatible with ESP-IDF's NVS library.
use defmt::{info, warn};
use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, mutex::Mutex};
use esp_bootloader_esp_idf::partitions::{
    DataPartitionSubType, FlashStorage, PARTITION_TABLE_MAX_LEN, PartitionEntry, PartitionType,
    read_partition_table,
};
use serde::{Serialize, de::DeserializeOwned};
use sonolux_runtime::store::{self, SECTORS, Slot, StoreError};

pub type SharedStorage = Mutex<CriticalSectionRawMutex, Storage>;

pub struct Storage {
    flash: FlashStorage<'static>,
    /// `None` when there is no usable partition: the device then works without
    /// persistence instead of writing somewhere else.
    partition: Option<PartitionEntry>,
}

impl Storage {
    pub fn new(flash: esp_hal::peripherals::FLASH<'static>) -> Self {
        let mut flash = FlashStorage::new(flash);
        let table = crate::mk_static!([u8; PARTITION_TABLE_MAX_LEN], [0; PARTITION_TABLE_MAX_LEN]);
        let partition = read_partition_table(&mut flash, table)
            .and_then(|table| table.find_partition(PartitionType::Data(DataPartitionSubType::Nvs)))
            .ok()
            .flatten()
            .filter(|p| p.len() >= SECTORS * FlashStorage::SECTOR_SIZE && !p.is_read_only());
        match &partition {
            Some(p) => info!("Settings partition at {:#x}", p.offset()),
            None => warn!("No usable NVS partition: settings will not be stored"),
        }
        Self { flash, partition }
    }

    pub fn load<T: DeserializeOwned>(&mut self, slot: Slot) -> Option<T> {
        let mut region = self.partition?.as_flash_region(&mut self.flash);
        store::load(&mut region.as_nor_flash().ok()?, slot)
    }

    pub fn save<T: Serialize>(&mut self, slot: Slot, value: &T) -> Result<(), StoreError> {
        let partition = self.partition.ok_or(StoreError::Flash)?;
        let mut region = partition.as_flash_region(&mut self.flash);
        let mut flash = region.as_nor_flash().map_err(|_| StoreError::Flash)?;
        store::save(&mut flash, slot, value)
    }
}
