PRAGMA foreign_keys=ON;
PRAGMA user_version=4;

CREATE TABLE station (
    provider TEXT NOT NULL,
    code TEXT NOT NULL,
    name TEXT,
    municipality TEXT,
    region TEXT,
    uf TEXT,
    latitude REAL,
    longitude REAL,
    elevation_m REAL,
    founded_on TEXT,
    PRIMARY KEY(provider,code)
);
CREATE TABLE dataset (
    id TEXT PRIMARY KEY,
    provider TEXT NOT NULL,
    product TEXT NOT NULL,
    station_code TEXT,
    variable TEXT NOT NULL,
    units TEXT NOT NULL,
    statistic TEXT NOT NULL,
    time_kind TEXT NOT NULL CHECK(time_kind IN ('offset_timestamps','local_datetime','calendar_date')),
    utc_offset_seconds INTEGER CHECK(utc_offset_seconds BETWEEN -86399 AND 86399),
    timezone_name TEXT,
    day_start TEXT,
    day_label TEXT CHECK(day_label IN ('start_date','end_date')),
    file_stem TEXT NOT NULL UNIQUE COLLATE NOCASE,
    grid_reference TEXT,
    CHECK(utc_offset_seconds IS NULL OR timezone_name IS NULL),
    CHECK(
      (time_kind='offset_timestamps' AND utc_offset_seconds IS NULL AND timezone_name IS NULL AND day_start IS NULL AND day_label IS NULL) OR
      (time_kind='local_datetime' AND (utc_offset_seconds IS NOT NULL OR timezone_name IS NOT NULL) AND day_start IS NULL AND day_label IS NULL) OR
      (time_kind='calendar_date' AND (
        (utc_offset_seconds IS NULL AND timezone_name IS NULL AND day_start IS NULL AND day_label IS NULL) OR
        ((utc_offset_seconds IS NOT NULL OR timezone_name IS NOT NULL) AND day_start IS NOT NULL AND day_label IS NOT NULL)
      ))
    ),
    FOREIGN KEY(provider,station_code) REFERENCES station(provider,code)
);
CREATE INDEX dataset_lookup ON dataset(provider,product,station_code,variable);
CREATE TABLE dataset_attribute (
    dataset TEXT NOT NULL REFERENCES dataset(id),
    name TEXT NOT NULL,
    value TEXT NOT NULL,
    PRIMARY KEY(dataset,name)
);
CREATE TABLE artifact (
    id INTEGER PRIMARY KEY,
    dataset TEXT NOT NULL REFERENCES dataset(id),
    file TEXT NOT NULL UNIQUE COLLATE NOCASE,
    first INTEGER NOT NULL,
    last INTEGER NOT NULL,
    first_label TEXT NOT NULL,
    last_label TEXT NOT NULL,
    samples INTEGER NOT NULL
);
CREATE INDEX artifact_time ON artifact(dataset,first,last);
