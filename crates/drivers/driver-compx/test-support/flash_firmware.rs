//! Report-8 firmware simulator for the drivers that share the CompX flash commands. Their tests
//! include this file with `#[path]`. It is written from `docs/protocols/compx-report8.md`.

use std::collections::BTreeMap;

use agnoperiph_transport::{ReportKind, VirtualFirmware, VirtualReply};

pub struct FlashFirmware {
    pub flash: BTreeMap<u16, u8>,
    /// Handshake answer: CID, MID, device type and dongle type.
    pub identity: [u8; 4],
}

/// Slots 0 to 5 of a new mouse.
#[rustfmt::skip]
const FACTORY_BUTTONS: [u8; 24] = [
    0x01, 0x01, 0x00, 0x53, 0x01, 0x02, 0x00, 0x52, 0x01, 0x04, 0x00, 0x50,
    0x01, 0x08, 0x00, 0x4C, 0x01, 0x10, 0x00, 0x44, 0x02, 0x01, 0x00, 0x52,
];

impl FlashFirmware {
    /// Starts with the settings that every one of these drivers reads. `stage` is one encoded
    /// 4-byte DPI record.
    pub fn new(identity: [u8; 4], lift_off: u8, stage: [u8; 4]) -> Self {
        let mut firmware = Self {
            flash: BTreeMap::new(),
            identity,
        };
        for (address, value) in [
            (0, 1),
            (2, 2),
            (4, 0),
            (10, lift_off),
            (169, 4),
            (171, 0),
            (173, 6),
            (175, 0),
            (177, 0),
            (183, 6),
        ] {
            firmware.seed(address, &[value, 0x55u8.wrapping_sub(value)]);
        }
        firmware.seed(12, &stage);
        firmware.seed(16, &stage);
        firmware.seed(0x60, &FACTORY_BUTTONS);
        firmware
    }

    pub fn seed(&mut self, address: u16, bytes: &[u8]) {
        for (at, byte) in (address..).zip(bytes) {
            self.flash.insert(at, *byte);
        }
    }

    pub fn read(&self, address: u16, len: usize) -> Vec<u8> {
        (address..)
            .take(len)
            .map(|at| self.flash.get(&at).copied().unwrap_or(0xFF))
            .collect()
    }
}

impl VirtualFirmware for FlashFirmware {
    fn handle(&mut self, kind: ReportKind, report: &[u8]) -> Vec<VirtualReply> {
        assert_eq!(kind, ReportKind::Output);
        assert_eq!(report.iter().fold(0u8, |a, b| a.wrapping_add(*b)), 0x55);
        let address = u16::from_be_bytes([report[3], report[4]]);
        let len = usize::from(report[5]);
        let payload = match report[1] {
            0x01 => {
                let mut payload = vec![9; 4];
                payload.extend_from_slice(&self.identity);
                payload
            }
            0x03 => vec![1],
            0x04 => vec![76, 0, 0x0F, 0xA0],
            0x07 => {
                let bytes = report[6..6 + len].to_vec();
                self.seed(address, &bytes);
                bytes
            }
            0x08 => self.read(address, len),
            0x0E => vec![0],
            0x12 => vec![1, 0x18],
            other => panic!("the driver sent command 0x{other:02X}"),
        };
        let mut frame = [0u8; 17];
        frame[..6].copy_from_slice(&report[..6]);
        frame[2] = 0;
        frame[6..6 + payload.len()].copy_from_slice(&payload);
        let sum = frame[..16].iter().fold(0u8, |a, b| a.wrapping_add(*b));
        frame[16] = 0x55u8.wrapping_sub(sum);
        vec![VirtualReply::Input(frame.to_vec())]
    }
}
