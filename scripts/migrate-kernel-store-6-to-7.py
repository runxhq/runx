"""Copy a quiesced runx v6 SQLite kernel store to the v7 format."""

import argparse
from contextlib import closing
import os
from pathlib import Path
import sqlite3
from tempfile import TemporaryDirectory


APPLICATION_ID = 0x52554E4B


def migrate(source: Path, destination: Path) -> None:
    with TemporaryDirectory(dir=destination.parent) as directory:
        copy = Path(directory) / destination.name
        source_uri = source.resolve(strict=True).as_uri() + "?mode=ro"
        with closing(sqlite3.connect(source_uri, uri=True)) as original:
            with closing(sqlite3.connect(copy)) as upgraded:
                original.backup(upgraded)

                # Check the snapshot itself, with any committed WAL included.
                application_id = upgraded.execute("PRAGMA application_id").fetchone()[0]
                version = upgraded.execute("PRAGMA user_version").fetchone()[0]
                if (application_id, version) != (APPLICATION_ID, 6):
                    raise ValueError("source must be a runx kernel store at version 6")
                if upgraded.execute("PRAGMA integrity_check").fetchall() != [("ok",)]:
                    raise ValueError("source failed SQLite integrity verification")

                upgraded.execute("PRAGMA journal_mode = DELETE")
                upgraded.execute("PRAGMA user_version = 7")

        # Publish a complete private file and refuse to overwrite an existing one.
        copy.chmod(0o600)
        os.link(copy, destination)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("destination", type=Path)
    arguments = parser.parse_args()
    try:
        migrate(arguments.source, arguments.destination)
    except (OSError, ValueError, sqlite3.Error) as error:
        parser.exit(1, f"{error}\n")
