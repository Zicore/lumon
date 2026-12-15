//! Validates runner messages before decoding.
//!
//! Protobuf decoding allocates lists before validation can count their elements. Each empty element
//! takes two bytes on the wire and a full structure in memory. A 1 MiB message of empty ticks would
//! expand to over 100 MiB. This allocation-free pass reads field headers, counts list elements at
//! each level and estimates decoded memory use. Decode only after these checks pass.

use std::mem::size_of;

use crate::convert::MAX_BUCKETS;
use crate::convert::{MAX_CAPABILITIES, MAX_FRAMES, MAX_GPUS, MAX_ITEMS, MAX_PROCESSES};
use crate::messages::{Bucket, Churn, Disk, Fan, Frame, Gpu, Key, Meta, Update, Usage};

/// Maximum memory budget for decoding one message.
pub const DECODE_BUDGET: usize = 16 * 1024 * 1024;

enum Value<'a> {
    Varint,
    Fixed,
    Bytes(&'a [u8]),
}

struct Fields<'a> {
    bytes: &'a [u8],
}

impl<'a> Fields<'a> {
    fn varint(&mut self) -> Result<u64, String> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let (&byte, rest) = self.bytes.split_first().ok_or("truncated")?;
            self.bytes = rest;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err("varint too long".to_string())
    }

    fn skip(&mut self, count: usize) -> Result<&'a [u8], String> {
        if self.bytes.len() < count {
            return Err("truncated".to_string());
        }
        let (taken, rest) = self.bytes.split_at(count);
        self.bytes = rest;
        Ok(taken)
    }

    fn next(&mut self) -> Result<Option<(u64, Value<'a>)>, String> {
        if self.bytes.is_empty() {
            return Ok(None);
        }
        let key = self.varint()?;
        let value = match key & 7 {
            0 => {
                self.varint()?;
                Value::Varint
            }
            1 => {
                self.skip(8)?;
                Value::Fixed
            }
            2 => {
                let length = usize::try_from(self.varint()?).map_err(|_| "length")?;
                Value::Bytes(self.skip(length)?)
            }
            5 => {
                self.skip(4)?;
                Value::Fixed
            }
            other => return Err(format!("wire type {other}")),
        };
        Ok(Some((key >> 3, value)))
    }
}

struct Budget(usize);

impl Budget {
    fn add(&mut self, count: usize, each: usize) -> Result<(), String> {
        self.0 = self.0.saturating_add(count.saturating_mul(each));
        if self.0 > DECODE_BUDGET {
            return Err(format!(
                "would need more than {} MiB to decode",
                DECODE_BUDGET >> 20
            ));
        }
        Ok(())
    }
}

fn limit(name: &str, count: usize, most: usize) -> Result<(), String> {
    if count > most {
        return Err(format!("{count} {name}, at most {most}"));
    }
    Ok(())
}

fn sensors(bytes: &[u8], budget: &mut Budget) -> Result<(), String> {
    let (mut ccds, mut fans) = (0usize, 0usize);
    let mut fields = Fields { bytes };
    while let Some((field, value)) = fields.next()? {
        match (field, value) {
            (2, Value::Bytes(packed)) => ccds += packed.len() / 4,
            (2, _) => ccds += 1,
            (5, _) => fans += 1,
            _ => {}
        }
    }
    limit("ccds", ccds, MAX_ITEMS)?;
    limit("fans", fans, MAX_ITEMS)?;
    budget.add(ccds, size_of::<f32>())?;
    budget.add(fans, size_of::<Fan>())
}

fn system(bytes: &[u8], budget: &mut Budget) -> Result<(), String> {
    let (mut cores, mut disks, mut gpus) = (0usize, 0usize, 0usize);
    let mut fields = Fields { bytes };
    while let Some((field, value)) = fields.next()? {
        match (field, value) {
            // Packed or individually encoded.
            (2, Value::Bytes(packed)) => cores += packed.len() / 4,
            (2, _) => cores += 1,
            (18, _) => disks += 1,
            (22, Value::Bytes(inner)) => sensors(inner, budget)?,
            (24, _) => gpus += 1,
            _ => {}
        }
    }
    limit("cores", cores, MAX_ITEMS)?;
    limit("disks", disks, MAX_ITEMS)?;
    limit("gpus", gpus, MAX_GPUS)?;
    budget.add(cores, size_of::<f32>())?;
    budget.add(disks, size_of::<Disk>())?;
    budget.add(gpus, size_of::<Gpu>())
}

fn frame(bytes: &[u8], budget: &mut Budget) -> Result<(), String> {
    let (mut usage, mut churn) = (0usize, 0usize);
    let mut fields = Fields { bytes };
    while let Some((field, value)) = fields.next()? {
        match (field, value) {
            (3, Value::Bytes(inner)) => system(inner, budget)?,
            (4, _) => usage += 1,
            (5, _) => churn += 1,
            _ => {}
        }
    }
    limit("usage in a frame", usage, MAX_PROCESSES)?;
    limit("churn", churn, MAX_ITEMS)?;
    budget.add(usage, size_of::<Usage>())?;
    budget.add(churn, size_of::<Churn>())
}

fn update(bytes: &[u8], budget: &mut Budget) -> Result<(), String> {
    let (mut metas, mut frames, mut live, mut usage) = (0usize, 0usize, 0usize, 0usize);
    let mut fields = Fields { bytes };
    while let Some((field, value)) = fields.next()? {
        match (field, value) {
            (3, _) => metas += 1,
            (4, Value::Bytes(inner)) => {
                frames += 1;
                limit("frames", frames, MAX_FRAMES)?;
                budget.add(1, size_of::<Frame>())?;
                frame(inner, budget)?;
            }
            (4, _) => frames += 1,
            (5, _) => live += 1,
            (6, _) => usage += 1,
            _ => {}
        }
    }
    limit("metas", metas, MAX_PROCESSES)?;
    limit("frames", frames, MAX_FRAMES)?;
    limit("live", live, MAX_PROCESSES)?;
    limit("usage", usage, MAX_PROCESSES)?;
    budget.add(size_of::<Update>(), 1)?;
    budget.add(metas, size_of::<Meta>())?;
    budget.add(live, size_of::<Key>())?;
    budget.add(usage, size_of::<Usage>())
}

/// `Hello` contains lists of strings for capabilities and GPU names.
fn hello(bytes: &[u8], budget: &mut Budget) -> Result<(), String> {
    let (mut capabilities, mut gpu_names) = (0usize, 0usize);
    let mut fields = Fields { bytes };
    while let Some((field, _)) = fields.next()? {
        match field {
            7 => capabilities += 1,
            11 => gpu_names += 1,
            _ => {}
        }
    }
    limit("capabilities", capabilities, MAX_CAPABILITIES)?;
    limit("gpu names", gpu_names, MAX_GPUS)?;
    budget.add(capabilities + gpu_names, size_of::<String>())
}

/// History chunks contain ticks as in an update, plus one-minute buckets.
fn history(bytes: &[u8], budget: &mut Budget) -> Result<(), String> {
    let (mut metas, mut frames, mut buckets) = (0usize, 0usize, 0usize);
    let mut fields = Fields { bytes };
    while let Some((field, value)) = fields.next()? {
        match (field, value) {
            (3, Value::Bytes(inner)) => {
                frames += 1;
                limit("frames", frames, MAX_FRAMES)?;
                budget.add(1, size_of::<Frame>())?;
                frame(inner, budget)?;
            }
            (3, _) => frames += 1,
            (4, _) => metas += 1,
            (5, _) => buckets += 1,
            _ => {}
        }
    }
    limit("metas", metas, MAX_PROCESSES)?;
    limit("frames", frames, MAX_FRAMES)?;
    limit("buckets", buckets, MAX_BUCKETS)?;
    budget.add(metas, size_of::<Meta>())?;
    budget.add(buckets, size_of::<Bucket>())
}

/// Checks encoded `RunnerMessage` bytes against list limits at each level and verifies that
/// estimated memory use fits within [`DECODE_BUDGET`].
pub fn check_runner_message(bytes: &[u8]) -> Result<(), String> {
    let mut budget = Budget(0);
    let mut fields = Fields { bytes };
    while let Some((field, value)) = fields.next()? {
        match (field, value) {
            (2, Value::Bytes(inner)) => hello(inner, &mut budget)?,
            (3, Value::Bytes(inner)) => update(inner, &mut budget)?,
            (4, Value::Bytes(inner)) => history(inner, &mut budget)?,
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use prost::Message;

    use super::*;
    use crate::messages::{Hello, RunnerBody, RunnerMessage, System};

    fn message(update: Update) -> Vec<u8> {
        RunnerMessage {
            body: Some(RunnerBody::Update(update)),
        }
        .encode_to_vec()
    }

    #[test]
    fn a_normal_update_passes() {
        let update = Update {
            baseline: true,
            frames: vec![
                Frame {
                    system: Some(System {
                        cpu_cores: vec![1.0; 16],
                        ..System::default()
                    }),
                    usage: vec![Usage::default(); 20],
                    ..Frame::default()
                };
                60
            ],
            live: vec![Key::default(); 500],
            usage: vec![Usage::default(); 500],
            metas: vec![Meta::default(); 500],
            ..Update::default()
        };
        assert_eq!(check_runner_message(&message(update)), Ok(()));
    }

    #[test]
    fn many_empty_elements_are_refused_before_decoding() {
        // About 1 MiB of empty ticks on the wire would exceed 100 MiB after decoding.
        let frames = Update {
            frames: vec![Frame::default(); 500_000],
            ..Update::default()
        };
        let bytes = message(frames);
        assert!(bytes.len() <= 1024 * 1024 + 16);
        assert!(check_runner_message(&bytes).unwrap_err().contains("frames"));
        // The same number of items nested in a few ticks.
        let nested = Update {
            frames: vec![
                Frame {
                    usage: vec![Usage::default(); 15_000],
                    ..Frame::default()
                };
                30
            ],
            ..Update::default()
        };
        assert!(
            check_runner_message(&message(nested))
                .unwrap_err()
                .contains("MiB")
        );
        let cores = Update {
            frames: vec![Frame {
                system: Some(System {
                    cpu_cores: vec![0.0; MAX_ITEMS + 1],
                    ..System::default()
                }),
                ..Frame::default()
            }],
            ..Update::default()
        };
        assert!(
            check_runner_message(&message(cores))
                .unwrap_err()
                .contains("cores")
        );
        assert!(
            check_runner_message(&[0x1a, 0xff]).is_err(),
            "abgeschnitten"
        );
    }

    /// Empty GPU entries and names each take two bytes on the wire but a full structure in memory.
    /// Count them before decoding.
    #[test]
    fn gpu_lists_are_refused_before_decoding() {
        let gpus = Update {
            frames: vec![Frame {
                system: Some(System {
                    gpus: vec![Gpu::default(); 300_000],
                    ..System::default()
                }),
                ..Frame::default()
            }],
            ..Update::default()
        };
        assert!(
            check_runner_message(&message(gpus))
                .unwrap_err()
                .contains("gpus")
        );
        let hello = |gpu_names: usize, capabilities: usize| {
            RunnerMessage {
                body: Some(RunnerBody::Hello(Hello {
                    gpu_names: vec![String::new(); gpu_names],
                    capabilities: vec![String::new(); capabilities],
                    ..Hello::default()
                })),
            }
            .encode_to_vec()
        };
        assert_eq!(
            check_runner_message(&hello(MAX_GPUS, MAX_CAPABILITIES)),
            Ok(())
        );
        assert!(check_runner_message(&hello(1_000_000, 0)).is_err());
        assert!(check_runner_message(&hello(0, 1_000_000)).is_err());
    }
}
