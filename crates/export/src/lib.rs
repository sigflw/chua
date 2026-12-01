//! Export selected data without loading the entire collection into memory.
use anyhow::Result;
use chua_store::{Collection, Selection};
use std::io::Write;

/// Long-form CSV: time, dimension coordinates, value. Missing values are blank.
pub fn csv(
    collection: &Collection,
    dataset: &str,
    selection: &Selection,
    output: impl Write,
) -> Result<()> {
    let mut writer = ::csv::Writer::from_writer(output);
    let mut header = false;
    collection.visit(dataset, selection, |block| {
        if !header {
            let columns = std::iter::once("time")
                .chain(block.axes.iter().map(|a| a.name.as_str()))
                .chain(std::iter::once("value"));
            writer.write_record(columns)?;
            header = true;
        }
        let frame = block.frame_size();
        for (index, value) in block.values.iter().enumerate() {
            let mut row = vec![block.times[index / frame].clone()];
            let mut offset = index % frame;
            let mut coordinates = vec![0; block.axes.len()];
            for (i, axis) in block.axes.iter().enumerate().rev() {
                coordinates[i] = offset % axis.values.len();
                offset /= axis.values.len();
            }
            row.extend(
                block
                    .axes
                    .iter()
                    .zip(coordinates)
                    .map(|(a, i)| a.values[i].to_string()),
            );
            row.push(value.map(|v| v.to_string()).unwrap_or_default());
            writer.write_record(row)?;
        }
        Ok(())
    })?;
    if !header {
        writer.write_record(["time", "value"])?;
    }
    writer.flush()?;
    Ok(())
}
