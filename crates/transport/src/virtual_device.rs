//! Stateful virtual firmware for drivers whose hardware nobody on the team owns.
//!
//! [`MockHidTransport`](crate::MockHidTransport) replays a scripted list of replies, so a test
//! has to know every request in advance. A [`VirtualHidDevice`] instead runs a small model of the
//! mouse firmware: writes change its memory, and later reads return that memory. A driver that
//! writes the wrong offset, or decodes a value differently from how it encodes it, fails the
//! round trip in [`crate::conformance`].

use std::collections::VecDeque;
use std::fmt;
use std::time::Duration;

use crate::descriptor::HidDeviceDescriptor;
use crate::error::{TransportError, TransportResult};
use crate::mock::RecordedWrite;
use crate::packet::ReportKind;
use crate::traits::HidTransport;

/// One reply produced by a [`VirtualFirmware`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VirtualReply {
    /// Queued for the next `read_input_report`.
    Input(Vec<u8>),
    /// Queued for the next `get_feature_report`; the last one stays readable, as on real devices.
    Feature(Vec<u8>),
}

/// Protocol model of one device: receives each host report and returns the device's replies.
pub trait VirtualFirmware: Send + Sync {
    fn handle(&mut self, kind: ReportKind, report: &[u8]) -> Vec<VirtualReply>;
}

/// [`HidTransport`] backed by a [`VirtualFirmware`] instead of a USB interface.
pub struct VirtualHidDevice<F: VirtualFirmware> {
    descriptor: HidDeviceDescriptor,
    firmware: F,
    input: VecDeque<Vec<u8>>,
    feature: VecDeque<Vec<u8>>,
    notification: Option<Vec<u8>>,
    writes: Vec<RecordedWrite>,
}

impl<F: VirtualFirmware> fmt::Debug for VirtualHidDevice<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VirtualHidDevice")
            .field("descriptor", &self.descriptor)
            .field("queued_input", &self.input.len())
            .field("writes", &self.writes.len())
            .finish_non_exhaustive()
    }
}

impl<F: VirtualFirmware> VirtualHidDevice<F> {
    pub fn new(descriptor: HidDeviceDescriptor, firmware: F) -> Self {
        Self {
            descriptor,
            firmware,
            input: VecDeque::new(),
            feature: VecDeque::new(),
            notification: None,
            writes: Vec::new(),
        }
    }

    /// Makes the device chatty: the frame already waits in the OS queue when the driver connects,
    /// and is sent again in front of every reply.
    pub fn with_notification_noise(mut self, frame: Vec<u8>) -> Self {
        self.input.push_back(frame.clone());
        self.notification = Some(frame);
        self
    }

    pub const fn firmware(&self) -> &F {
        &self.firmware
    }

    pub const fn firmware_mut(&mut self) -> &mut F {
        &mut self.firmware
    }

    /// Every report the driver put on the wire, reads and writes alike.
    pub fn sent_reports(&self) -> &[RecordedWrite] {
        &self.writes
    }

    fn exchange(&mut self, kind: ReportKind, report: &[u8]) {
        self.writes.push(RecordedWrite {
            kind,
            bytes: report.to_vec(),
        });
        if kind == ReportKind::Feature {
            self.feature.clear();
        }
        for reply in self.firmware.handle(kind, report) {
            match reply {
                VirtualReply::Input(frame) => {
                    if let Some(noise) = &self.notification {
                        self.input.push_back(noise.clone());
                    }
                    self.input.push_back(frame);
                }
                VirtualReply::Feature(frame) => self.feature.push_back(frame),
            }
        }
    }
}

fn copy_into(buf: &mut [u8], frame: &[u8]) -> usize {
    let len = frame.len().min(buf.len());
    buf[..len].copy_from_slice(&frame[..len]);
    len
}

impl<F: VirtualFirmware> HidTransport for VirtualHidDevice<F> {
    fn descriptor(&self) -> &HidDeviceDescriptor {
        &self.descriptor
    }

    fn send_output_report(&mut self, report: &[u8]) -> TransportResult<usize> {
        self.exchange(ReportKind::Output, report);
        Ok(report.len())
    }

    fn read_input_report(&mut self, buf: &mut [u8], timeout: Duration) -> TransportResult<usize> {
        let frame = self.input.pop_front().ok_or(TransportError::Timeout {
            timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
        })?;
        Ok(copy_into(buf, &frame))
    }

    fn drain_input_reports(&mut self) -> TransportResult<usize> {
        let count = self.input.len();
        self.input.clear();
        Ok(count)
    }

    fn send_feature_report(&mut self, report: &[u8]) -> TransportResult<()> {
        self.exchange(ReportKind::Feature, report);
        Ok(())
    }

    fn get_feature_report(&mut self, buf: &mut [u8]) -> TransportResult<usize> {
        let frame = if self.feature.len() > 1 {
            self.feature.pop_front()
        } else {
            self.feature.front().cloned()
        };
        let frame = frame.ok_or(TransportError::MockQueueEmpty {
            operation: "virtual_feature_reply",
        })?;
        Ok(copy_into(buf, &frame))
    }
}
