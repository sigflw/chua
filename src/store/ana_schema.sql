PRAGMA user_version=1;

CREATE TABLE record (
    kind TEXT NOT NULL CHECK(kind IN ('gauging','segment','survey')),
    source TEXT NOT NULL,
    station TEXT NOT NULL,
    id TEXT NOT NULL,
    start TEXT NOT NULL,
    end TEXT,
    payload TEXT NOT NULL CHECK(json_valid(payload)),
    PRIMARY KEY(kind,source,station,id)
);
CREATE INDEX station_date ON record(station,start);
CREATE UNIQUE INDEX survey_source_id ON record(source,id) WHERE kind='survey';

CREATE TABLE point (
    source TEXT NOT NULL,
    survey_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL,
    payload TEXT NOT NULL CHECK(json_valid(payload)),
    PRIMARY KEY(source,survey_id,ordinal)
);
