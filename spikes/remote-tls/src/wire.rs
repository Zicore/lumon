//! Test compatibility between older and newer Protobuf messages.
//! Define messages by hand with `prost`, without `protoc` or code generation.

/// Runner snapshot, version 1.
#[derive(Clone, PartialEq, prost::Message)]
pub struct SnapshotV1 {
    #[prost(uint64, tag = "1")]
    pub seq: u64,
    #[prost(uint64, tag = "2")]
    pub time_ms: u64,
    #[prost(float, tag = "3")]
    pub cpu_percent: f32,
    #[prost(message, repeated, tag = "4")]
    pub processes: Vec<ProcessV1>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct ProcessV1 {
    #[prost(uint32, tag = "1")]
    pub pid: u32,
    #[prost(uint64, tag = "2")]
    pub start_time: u64,
    #[prost(float, tag = "3")]
    pub cpu_percent: f32,
    #[prost(uint64, tag = "4")]
    pub private_bytes: u64,
}

/// Version 2 adds an optional field. Versions 1 and 2 must read each other’s messages.
#[derive(Clone, PartialEq, prost::Message)]
pub struct SnapshotV2 {
    #[prost(uint64, tag = "1")]
    pub seq: u64,
    #[prost(uint64, tag = "2")]
    pub time_ms: u64,
    #[prost(float, tag = "3")]
    pub cpu_percent: f32,
    #[prost(message, repeated, tag = "4")]
    pub processes: Vec<ProcessV1>,
    /// Older runners omit this field. Treat a missing value as unknown, distinct from zero.
    #[prost(float, optional, tag = "5")]
    pub memory_pressure: Option<f32>,
}

#[cfg(test)]
mod tests {
    use prost::Message;

    use super::*;

    fn processes(count: u32) -> Vec<ProcessV1> {
        (0..count)
            .map(|pid| ProcessV1 {
                pid,
                start_time: 1_000_000 + u64::from(pid),
                cpu_percent: 0.5,
                private_bytes: 12 << 20,
            })
            .collect()
    }

    #[test]
    fn old_and_new_versions_read_each_other() {
        let new = SnapshotV2 {
            seq: 7,
            time_ms: 1_794_000_000_000,
            cpu_percent: 12.5,
            processes: processes(3),
            memory_pressure: Some(4.0),
        };
        let old = SnapshotV1::decode(new.encode_to_vec().as_slice()).unwrap();
        assert_eq!(old.seq, 7);
        assert_eq!(old.processes.len(), 3);
        let back = SnapshotV2::decode(old.encode_to_vec().as_slice()).unwrap();
        assert_eq!(back.memory_pressure, None, "missing values stay unknown");
    }

    #[test]
    fn a_tick_with_500_processes_stays_small() {
        let snapshot = SnapshotV1 {
            seq: 1,
            time_ms: 1_794_000_000_000,
            cpu_percent: 3.0,
            processes: processes(500),
        };
        let bytes = snapshot.encode_to_vec().len();
        println!("500 processes: {bytes} bytes");
        assert!(bytes < 16 * 1024, "{bytes}");
        // Malformed input should return an error without panicking.
        assert!(SnapshotV1::decode(&[0xff, 0xff, 0xff][..]).is_err());
    }
}
