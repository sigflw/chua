# ANA and INMET observations CLI

A planned Rust CLI for retrieving historical and incremental meteorological and
hydrological observations from ANA and INMET into SQLite.

This repository currently contains the agreed scope, source investigation, and
[implementation plan](docs/implementation-plan.md). No Rust application has been
implemented yet.

The initial implementation will prioritize bulk historical downloads for ANA
conventional and telemetry stations and INMET automatic stations. INMET
conventional records will initially be imported from manually requested BDMEP
exports. Station, date, and variable selection will support nationwide retrieval
of all available history.

`scratch/history.sqlite` is a proof-of-concept reference, not the application's
database. The application will use a fresh database; backward compatibility is
not a requirement.

Downloaded source files will be temporary. SQLite will retain observations,
provider metadata, request records, a retrieval manifest, and synchronization
state. A structured log will record operational events without credentials.
