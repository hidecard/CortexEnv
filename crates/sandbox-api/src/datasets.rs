//! Dataset analysis (Phase 19, TODO 370).
//!
//! Reads a Parquet file's schema, row counts and sample rows without
//! executing anything. The file is analysed in memory from the uploaded
//! bytes (capped at [`MAX_DATASET_BYTES`]); nothing is persisted, so
//! analysis needs no role beyond being authenticated, unlike artifact
//! uploads. Only the `parquet` crate's Row API is used — no arrow —
//! plus the common codecs (Snappy, Zstd, LZ4, GZIP). A file compressed
//! with a codec this build does not enable (for example Brotli) fails
//! with a named error instead of a silent skip.

use parquet::file::reader::{FileReader, SerializedFileReader};
use parquet::record::Field;
use serde::Serialize;

/// Largest dataset the analysis endpoint accepts (matches the web
/// UI's 10 MB per-file upload cap).
pub const MAX_DATASET_BYTES: usize = 10 * 1024 * 1024;

/// Sample rows returned with an analysis.
pub const MAX_SAMPLE_ROWS: usize = 5;

/// One column of a Parquet schema.
#[derive(Debug, Clone, Serialize)]
pub struct DatasetColumn {
    /// Column name.
    pub name: String,
    /// Physical type (`INT64`, `BYTE_ARRAY`, …).
    pub physical_type: String,
    /// Logical type (`String`, `Decimal(10, 2)`, …) when the file
    /// carries one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logical_type: Option<String>,
}

/// The analysis of one Parquet file.
#[derive(Debug, Clone, Serialize)]
pub struct DatasetAnalysis {
    /// Always `"parquet"`.
    pub format: &'static str,
    /// Uploaded file name when the caller sent `X-Dataset-Name`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Uploaded size in bytes.
    pub size_bytes: usize,
    /// Total rows across all row groups.
    pub num_rows: i64,
    /// Number of row groups.
    pub num_row_groups: usize,
    /// Schema columns in file order.
    pub columns: Vec<DatasetColumn>,
    /// Up to [`MAX_SAMPLE_ROWS`] rows from the start of the file.
    pub sample_rows: Vec<serde_json::Value>,
}

fn field_to_json(field: &Field) -> serde_json::Value {
    match field {
        Field::Null => serde_json::Value::Null,
        Field::Bool(value) => serde_json::json!(value),
        Field::Byte(value) => serde_json::json!(value),
        Field::Short(value) => serde_json::json!(value),
        Field::Int(value) => serde_json::json!(value),
        Field::Long(value) => serde_json::json!(value),
        Field::UByte(value) => serde_json::json!(value),
        Field::UShort(value) => serde_json::json!(value),
        Field::UInt(value) => serde_json::json!(value),
        Field::ULong(value) => serde_json::json!(value),
        Field::Float(value) => serde_json::json!(value),
        Field::Double(value) => serde_json::json!(value),
        Field::Decimal(value) => serde_json::json!(format!("{value:?}")),
        Field::Str(value) => serde_json::json!(value),
        Field::Bytes(value) => {
            serde_json::json!(String::from_utf8_lossy(value.data()).into_owned())
        }
        Field::Date(value) => serde_json::json!(value),
        Field::TimeMillis(value) => serde_json::json!(value),
        Field::TimeMicros(value) => serde_json::json!(value),
        Field::TimestampMillis(value) => serde_json::json!(value),
        Field::TimestampMicros(value) => serde_json::json!(value),
        // Lists, maps and nested groups have no JSON primitive; show
        // their debug form so the sample still says something.
        other => serde_json::json!(format!("{other:?}")),
    }
}

/// Analyse Parquet `bytes`. Returns a human-readable error string
/// for every failure mode (not a Parquet file, truncated footer,
/// unsupported codec, corrupt rows).
pub fn analyze_parquet(bytes: &[u8], name: Option<String>) -> Result<DatasetAnalysis, String> {
    if bytes.len() < 12 || &bytes[..4] != b"PAR1" || &bytes[bytes.len() - 4..] != b"PAR1" {
        return Err("not a Parquet file (missing PAR1 marker)".to_string());
    }
    let reader = SerializedFileReader::new(bytes::Bytes::copy_from_slice(bytes))
        .map_err(|error| format!("could not read Parquet file: {error}"))?;
    let metadata = reader.metadata();
    let file_metadata = metadata.file_metadata();
    let schema = file_metadata.schema_descr();
    let columns = schema
        .columns()
        .iter()
        .map(|column| DatasetColumn {
            name: column.name().to_string(),
            physical_type: column.physical_type().to_string(),
            logical_type: column
                .logical_type_ref()
                .map(|logical| format!("{logical:?}")),
        })
        .collect();
    let mut sample_rows = Vec::new();
    let rows = reader
        .get_row_iter(None)
        .map_err(|error| format!("could not read Parquet rows: {error}"))?;
    for row in rows.take(MAX_SAMPLE_ROWS) {
        let row = row.map_err(|error| format!("could not read Parquet row: {error}"))?;
        let mut object = serde_json::Map::new();
        for (name, field) in row.get_column_iter() {
            object.insert(name.clone(), field_to_json(&field));
        }
        sample_rows.push(serde_json::Value::Object(object));
    }
    Ok(DatasetAnalysis {
        format: "parquet",
        name,
        size_bytes: bytes.len(),
        num_rows: file_metadata.num_rows(),
        num_row_groups: metadata.num_row_groups(),
        columns,
        sample_rows,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use parquet::basic::{LogicalType, Repetition, Type as PhysicalType};
    use parquet::data_type::{BoolType, ByteArray, ByteArrayType, DoubleType, Int64Type};
    use parquet::file::properties::WriterProperties;
    use parquet::file::writer::SerializedFileWriter;
    use parquet::schema::types::Type;
    use std::sync::Arc;

    fn test_schema() -> Type {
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
            .unwrap()
    }

    /// Build a small in-memory Parquet file with the crate's own
    /// column writers, so the tests never depend on an external
    /// fixture file. (Parquet 60 has no `Row` writer — columns are
    /// written one typed batch at a time.)
    pub fn make_test_parquet() -> Vec<u8> {
        let schema = Arc::new(test_schema());
        let mut buffer = Vec::new();
        let props = Arc::new(WriterProperties::default());
        let mut writer = SerializedFileWriter::new(&mut buffer, schema.clone(), props).unwrap();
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
        buffer
    }

    #[test]
    fn analysis_reports_schema_rows_and_samples() {
        let bytes = make_test_parquet();
        let analysis = analyze_parquet(&bytes, Some("test.parquet".into())).unwrap();
        assert_eq!(analysis.format, "parquet");
        assert_eq!(analysis.name.as_deref(), Some("test.parquet"));
        assert_eq!(analysis.num_rows, 3);
        assert_eq!(analysis.num_row_groups, 1);
        assert_eq!(analysis.columns.len(), 4);
        assert_eq!(analysis.columns[0].name, "id");
        assert_eq!(analysis.columns[0].physical_type, "INT64");
        assert_eq!(analysis.columns[1].name, "name");
        assert_eq!(analysis.columns[1].logical_type.as_deref(), Some("String"));
        assert_eq!(analysis.sample_rows.len(), 3);
        assert_eq!(analysis.sample_rows[0]["id"], 1);
        assert_eq!(analysis.sample_rows[0]["name"], "amy");
        assert_eq!(analysis.sample_rows[0]["score"], 9.5);
        assert_eq!(analysis.sample_rows[0]["active"], true);
        assert_eq!(analysis.sample_rows[2]["name"], "cy");
    }

    #[test]
    fn non_parquet_bytes_are_rejected() {
        assert!(analyze_parquet(b"hello world, not parquet", None).is_err());
        assert!(analyze_parquet(b"", None).is_err());
        assert!(analyze_parquet(b"PAR1PAR1", None).is_err());
    }
}
