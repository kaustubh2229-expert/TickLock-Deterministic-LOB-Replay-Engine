//! Background columnar telemetry export. The producer side is a bounded SPSC ring and performs
//! no file I/O or heap allocation after pipeline construction.

#[cfg(feature = "parquet")]
mod parquet_impl {
    use mem_infra::{OwnedConsumer, OwnedProducer, SpscRingBuffer};
    use parquet::data_type::{Int32Type, Int64Type};
    use parquet::file::properties::WriterProperties;
    use parquet::file::writer::SerializedFileWriter;
    use parquet::schema::parser::parse_message_type;
    use std::fs::File;
    use std::path::Path;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    use std::thread::{self, JoinHandle};

    #[repr(C)]
    #[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
    pub struct TelemetryRecord {
        pub timestamp_ns: u64,
        pub sequence_number: u64,
        pub event_kind: u16,
        pub symbol_id: u32,
        pub price_raw: i64,
        pub qty_raw: i64,
        pub state_hash: u64,
    }

    const ROWS: usize = 1024;
    const SCHEMA: &str = "message telemetry { REQUIRED INT64 timestamp_ns; REQUIRED INT64 sequence_number; REQUIRED INT32 event_kind; REQUIRED INT32 symbol_id; REQUIRED INT64 price_raw; REQUIRED INT64 qty_raw; REQUIRED INT64 state_hash; }";

    pub struct TelemetryProducer<const N: usize> {
        producer: OwnedProducer<TelemetryRecord, N>,
    }
    impl<const N: usize> TelemetryProducer<N> {
        #[inline]
        pub fn try_emit(&mut self, record: TelemetryRecord) -> Result<(), TelemetryRecord> {
            self.producer.try_push(record)
        }
    }

    pub struct TelemetryPipeline<const N: usize> {
        pub producer: TelemetryProducer<N>,
        stop: Arc<AtomicBool>,
        join: Option<JoinHandle<Result<(), String>>>,
    }

    impl<const N: usize> TelemetryPipeline<N> {
        pub fn start(path: &Path) -> Result<Self, String> {
            let file = File::create(path).map_err(|e| e.to_string())?;
            let (producer, consumer) = SpscRingBuffer::<TelemetryRecord, N>::new().split_owned();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_thread = Arc::clone(&stop);
            let join = thread::Builder::new()
                .name("ticklock-parquet-writer".into())
                .spawn(move || writer_loop::<N>(file, consumer, stop_thread))
                .map_err(|e| e.to_string())?;
            Ok(Self {
                producer: TelemetryProducer { producer },
                stop,
                join: Some(join),
            })
        }
        pub fn finish(mut self) -> Result<(), String> {
            self.stop.store(true, Ordering::Release);
            self.join
                .take()
                .expect("writer join exists")
                .join()
                .map_err(|_| "telemetry writer panicked".to_string())??;
            Ok(())
        }
    }

    fn writer_loop<const N: usize>(
        file: File,
        mut consumer: OwnedConsumer<TelemetryRecord, N>,
        stop: Arc<AtomicBool>,
    ) -> Result<(), String> {
        let schema = Arc::new(parse_message_type(SCHEMA).map_err(|e| e.to_string())?);
        let props = Arc::new(WriterProperties::builder().build());
        let mut writer =
            SerializedFileWriter::new(file, schema, props).map_err(|e| e.to_string())?;
        let mut rows = [TelemetryRecord::default(); ROWS];
        let mut idle = 0u32;
        loop {
            let count = consumer.try_pop_batch(&mut rows);
            if count > 0 {
                write_row_group(&mut writer, &rows[..count]).map_err(|e| e.to_string())?;
                idle = 0;
            } else if stop.load(Ordering::Acquire) {
                break;
            } else {
                idle = idle.saturating_add(1);
                std::hint::spin_loop();
                if idle > 10_000 {
                    thread::yield_now();
                    idle = 0;
                }
            }
        }
        writer.close().map_err(|e| e.to_string())?;
        Ok(())
    }

    fn write_row_group(
        writer: &mut SerializedFileWriter<File>,
        rows: &[TelemetryRecord],
    ) -> parquet::errors::Result<()> {
        let mut group = writer.next_row_group()?;
        let timestamps: Vec<i64> = rows.iter().map(|r| r.timestamp_ns as i64).collect();
        let sequences: Vec<i64> = rows.iter().map(|r| r.sequence_number as i64).collect();
        let kinds: Vec<i32> = rows.iter().map(|r| r.event_kind as i32).collect();
        let symbols: Vec<i32> = rows.iter().map(|r| r.symbol_id as i32).collect();
        let prices: Vec<i64> = rows.iter().map(|r| r.price_raw).collect();
        let quantities: Vec<i64> = rows.iter().map(|r| r.qty_raw).collect();
        let hashes: Vec<i64> = rows.iter().map(|r| r.state_hash as i64).collect();
        let int64_columns: [&[i64]; 5] = [&timestamps, &sequences, &prices, &quantities, &hashes];
        let int32_columns: [&[i32]; 2] = [&kinds, &symbols];
        let mut column_index = 0usize;
        while let Some(mut column) = group.next_column()? {
            match column_index {
                0 | 1 | 4 | 5 | 6 => {
                    let source_index = match column_index {
                        0 => 0,
                        1 => 1,
                        4 => 2,
                        5 => 3,
                        _ => 4,
                    };
                    column.typed::<Int64Type>().write_batch(
                        int64_columns[source_index],
                        None,
                        None,
                    )?;
                }
                2 | 3 => {
                    column.typed::<Int32Type>().write_batch(
                        int32_columns[column_index - 2],
                        None,
                        None,
                    )?;
                }
                _ => {
                    return Err(parquet::errors::ParquetError::General(
                        "unexpected telemetry column".into(),
                    ))
                }
            }
            column.close()?;
            column_index += 1;
        }
        group.close()?;
        Ok(())
    }
}

#[cfg(feature = "parquet")]
pub use parquet_impl::{TelemetryPipeline, TelemetryProducer, TelemetryRecord};

#[cfg(all(test, feature = "parquet"))]
mod tests {
    use super::*;
    use std::fs;
    #[test]
    fn writes_real_parquet_magic_and_rows() {
        let path =
            std::env::temp_dir().join(format!("ticklock_telemetry_{}.parquet", std::process::id()));
        let mut pipeline = TelemetryPipeline::<4096>::start(&path).unwrap();
        pipeline
            .producer
            .try_emit(TelemetryRecord {
                timestamp_ns: 10,
                sequence_number: 7,
                event_kind: 3,
                symbol_id: 1,
                price_raw: 100,
                qty_raw: 2,
                state_hash: 9,
            })
            .unwrap();
        pipeline
            .producer
            .try_emit(TelemetryRecord {
                timestamp_ns: 11,
                sequence_number: 8,
                event_kind: 4,
                symbol_id: 1,
                price_raw: 101,
                qty_raw: 1,
                state_hash: 10,
            })
            .unwrap();
        pipeline.finish().unwrap();
        let bytes = fs::read(&path).unwrap();
        assert!(bytes.len() > 8);
        assert_eq!(&bytes[..4], b"PAR1");
        assert_eq!(&bytes[bytes.len() - 4..], b"PAR1");
        let _ = fs::remove_file(path);
    }
}
