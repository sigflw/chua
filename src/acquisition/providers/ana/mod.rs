pub mod conventional;
mod hidroweb;
pub mod inspection;
pub mod telemetry_json;
pub mod telemetry_xml;
pub(crate) fn validate_stations(request: &crate::acquisition::Request) -> anyhow::Result<()> {
    anyhow::ensure!(
        request
            .stations
            .iter()
            .all(|s| s.bytes().all(|b| b.is_ascii_digit())),
        "ANA station codes must contain digits"
    );
    Ok(())
}
