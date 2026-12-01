PRAGMA foreign_keys=ON;
PRAGMA user_version=2;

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
    time_basis TEXT NOT NULL,
    directory TEXT NOT NULL UNIQUE COLLATE NOCASE,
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
