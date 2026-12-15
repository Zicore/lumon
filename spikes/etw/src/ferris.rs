//! Run the same measurements with ferrisetw, which resolves fields using TDH schemas.

use std::sync::{Arc, Mutex};

use ferrisetw::parser::Parser;
use ferrisetw::provider::{Provider, kernel_providers};
use ferrisetw::schema_locator::SchemaLocator;
use ferrisetw::trace::{KernelTrace, UserTrace};
use ferrisetw::{EventRecord, GUID};

use crate::collector::{Collector, Record, TOKEN};
use crate::own::SESSION_NAME;

const KERNEL_PROCESS_GUID: &str = "22fb2cd6-0e7b-422b-a0c7-2fad1fd0e716";

/// Check which of these fields appear in actual events.
const NUMERIC_CANDIDATES: &[&str] = &[
    "ProcessSequenceNumber",
    "ParentProcessSequenceNumber",
    "CreateTime",
    "ExitTime",
    "SessionID",
    "Flags",
    "ExitCode",
    "TokenElevationType",
    "HandleCount",
    "CommitCharge",
    "CommitPeak",
    "CPUCycleCount",
    "ReadOperationCount",
    "WriteOperationCount",
    "ReadTransferKiloBytes",
    "WriteTransferKiloBytes",
    "HardFaultCount",
];
const TEXT_CANDIDATES: &[&str] = &["ImageName", "PackageFullName", "CommandLine"];

enum Running {
    User(UserTrace),
    Kernel(KernelTrace),
}

pub struct Session {
    trace: Running,
    collector: Arc<Mutex<Collector>>,
}

impl Session {
    pub fn start_user(parent: u32) -> Result<Self, String> {
        let collector = Arc::new(Mutex::new(Collector::new(parent)));
        let shared = Arc::clone(&collector);
        let provider = Provider::by_guid(KERNEL_PROCESS_GUID)
            .any(0x10)
            .add_callback(move |record: &EventRecord, locator: &SchemaLocator| {
                on_user_event(record, locator, &mut shared.lock().unwrap());
            })
            .build();
        let trace = UserTrace::new()
            .named(SESSION_NAME.to_string())
            .enable(provider)
            .start_and_process()
            .map_err(|error| format!("{error:?}"))?;
        Ok(Self {
            trace: Running::User(trace),
            collector,
        })
    }

    pub fn start_kernel(parent: u32) -> Result<Self, String> {
        let collector = Arc::new(Mutex::new(Collector::new(parent)));
        let shared = Arc::clone(&collector);
        let provider = Provider::kernel(&kernel_providers::PROCESS_PROVIDER)
            .add_callback(move |record: &EventRecord, locator: &SchemaLocator| {
                on_kernel_event(record, locator, &mut shared.lock().unwrap());
            })
            .build();
        let trace = KernelTrace::new()
            .named(SESSION_NAME.to_string())
            .enable(provider)
            .start_and_process()
            .map_err(|error| format!("{error:?}"))?;
        Ok(Self {
            trace: Running::Kernel(trace),
            collector,
        })
    }

    pub fn stop(self) -> Result<Collector, String> {
        match self.trace {
            Running::User(trace) => trace.stop().map_err(|error| format!("{error:?}"))?,
            Running::Kernel(trace) => trace.stop().map_err(|error| format!("{error:?}"))?,
        }
        // ferrisetw hides the consumer thread. Allow time for pending events to arrive.
        std::thread::sleep(std::time::Duration::from_millis(500));
        let guard = self.collector.lock().map_err(|_| "collector panicked")?;
        let mut copy = Collector::new(0);
        copy.total_events = guard.total_events;
        copy.parse_errors = guard.parse_errors;
        copy.max_cmdline = guard.max_cmdline;
        copy.token_hits = guard.token_hits;
        copy.child_cycles = guard.child_cycles;
        copy.notes.clone_from(&guard.notes);
        copy.starts.extend(guard.starts.iter().map(copy_record));
        copy.ends.extend(guard.ends.iter().map(copy_record));
        Ok(copy)
    }
}

fn copy_record(record: &Record) -> Record {
    Record {
        pid: record.pid,
        timestamp: record.timestamp,
        latency: record.latency,
    }
}

fn describe(parser: &Parser, event: &str) -> String {
    let mut fields = Vec::new();
    for name in NUMERIC_CANDIDATES {
        if let Ok(value) = parser.try_parse::<u32>(name) {
            fields.push(format!("{name}={value}"));
        } else if let Ok(value) = parser.try_parse::<u64>(name) {
            fields.push(format!("{name}={value}"));
        }
    }
    for name in TEXT_CANDIDATES {
        if let Ok(value) = parser.try_parse::<String>(name) {
            let shown: String = value.chars().take(120).collect();
            fields.push(format!("{name}={shown}"));
        }
    }
    format!("{event} fields: {}", fields.join(" "))
}

fn on_user_event(record: &EventRecord, locator: &SchemaLocator, collector: &mut Collector) {
    collector.total_events += 1;
    let id = record.event_id();
    if id != 1 && id != 2 {
        return;
    }
    let Ok(schema) = locator.event_schema(record) else {
        collector.parse_errors += 1;
        return;
    };
    let parser = Parser::create(record, &schema);
    let Ok(pid) = parser.try_parse::<u32>("ProcessID") else {
        collector.parse_errors += 1;
        return;
    };
    let timestamp = record.raw_timestamp();
    if id == 2 {
        let tracked = collector.on_end(pid, timestamp);
        if tracked && let Ok(cycles) = parser.try_parse::<u64>("CPUCycleCount") {
            collector.child_cycles += cycles;
        }
        if tracked && collector.ends.len() <= 2 {
            collector.note(|| {
                let version = record.version();
                describe(&parser, &format!("stop v{version}"))
            });
        }
        return;
    }
    let Ok(parent) = parser.try_parse::<u32>("ParentProcessID") else {
        collector.parse_errors += 1;
        return;
    };
    collector.on_start(pid, parent, timestamp);
    if collector.is_child(parent) && collector.starts.len() <= 2 {
        collector.note(|| {
            let version = record.version();
            describe(&parser, &format!("start v{version}"))
        });
    }
}

fn on_kernel_event(record: &EventRecord, locator: &SchemaLocator, collector: &mut Collector) {
    collector.total_events += 1;
    let opcode = record.opcode();
    if record.provider_id() != GUID::from_u128(0x3d6fa8d0_fe05_11d0_9dda_00c04fd7ba7c)
        || (opcode != 1 && opcode != 2)
    {
        return;
    }
    let Ok(schema) = locator.event_schema(record) else {
        collector.parse_errors += 1;
        return;
    };
    let parser = Parser::create(record, &schema);
    let (Ok(pid), Ok(parent)) = (
        parser.try_parse::<u32>("ProcessId"),
        parser.try_parse::<u32>("ParentId"),
    ) else {
        collector.parse_errors += 1;
        return;
    };
    let timestamp = record.raw_timestamp();
    if opcode == 2 {
        let _ = collector.on_end(pid, timestamp);
        return;
    }
    collector.on_start(pid, parent, timestamp);
    if collector.is_child(parent) {
        let command = parser
            .try_parse::<String>("CommandLine")
            .unwrap_or_default();
        collector.on_cmdline(command.encode_utf16().count(), command.contains(TOKEN));
        collector.note(|| {
            let image = parser
                .try_parse::<String>("ImageFileName")
                .unwrap_or_default();
            let shown: String = command.chars().take(160).collect();
            format!("start image={image} cmd={shown}")
        });
    }
}
