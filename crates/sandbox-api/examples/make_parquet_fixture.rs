//! Generate `web/tests/e2e/fixtures/sample.parquet` — a tiny 3-row
//! Parquet file used by the dataset-analysis E2E test.
//!
//! Run: `cargo run -p sandbox-api --example make_parquet_fixture`
//! from the repo root. The fixture is committed; re-run this only
//! when its schema changes. It uses the same column writers the
//! `datasets` unit tests use, so the fixture always matches what the
//! server can read.

use parquet::basic::{LogicalType, Repetition, Type as PhysicalType};
use parquet::data_type::{BoolType, ByteArray, ByteArrayType, DoubleType, Int64Type};
use parquet::file::properties::WriterProperties;
use parquet::file::writer::SerializedFileWriter;
use parquet::schema::types::Type;
use std::sync::Arc;

fn main() {
    let schema = Arc::new(
        Type::group_type_builder("schema")
            .with_fields(vec![
                Arc::new(
                    Type::primitive_type_builder("id", PhysicalType::INT64)
                        .with_repetition(Repetition::REQUIRED)
                        .build()
                        .unwrap(),
                ),
                Arc::new(
                    Type::primitive_type_builder("name", PhysicalType::BYTE_ARRAY)
                        .with_repetition(Repetition::REQUIRED)
                        .with_logical_type(Some(LogicalType::String))
                        .build()
                        .unwrap(),
                ),
                Arc::new(
                    Type::primitive_type_builder("score", PhysicalType::DOUBLE)
                        .with_repetition(Repetition::REQUIRED)
                        .build()
                        .unwrap(),
                ),
                Arc::new(
                    Type::primitive_type_builder("active", PhysicalType::BOOLEAN)
                        .with_repetition(Repetition::REQUIRED)
                        .build()
                        .unwrap(),
                ),
            ])
            .build()
            .unwrap(),
    );
    let path = "web/tests/e2e/fixtures/sample.parquet";
    let file = std::fs::File::create(path).unwrap();
    let props = Arc::new(WriterProperties::default());
    let mut writer = SerializedFileWriter::new(file, schema.clone(), props).unwrap();
    let mut group = writer.next_row_group().unwrap();
    let mut col = group.next_column().unwrap().unwrap();
    col.typed::<Int64Type>()
        .write_batch(&[1i64, 2, 3], None, None)
        .unwrap();
    col.close().unwrap();
    let mut col = group.next_column().unwrap().unwrap();
    col.typed::<ByteArrayType>()
        .write_batch(
            &[
                ByteArray::from("amy"),
                ByteArray::from("bo"),
                ByteArray::from("cy"),
            ],
            None,
            None,
        )
        .unwrap();
    col.close().unwrap();
    let mut col = group.next_column().unwrap().unwrap();
    col.typed::<DoubleType>()
        .write_batch(&[9.5f64, 7.25, 8.0], None, None)
        .unwrap();
    col.close().unwrap();
    let mut col = group.next_column().unwrap().unwrap();
    col.typed::<BoolType>()
        .write_batch(&[true, false, true], None, None)
        .unwrap();
    col.close().unwrap();
    group.close().unwrap();
    writer.close().unwrap();
    println!("wrote {path}");
}
