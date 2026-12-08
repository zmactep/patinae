# PRS Upgrade

`prs-upgrade` reads historical session files with the same decoder as the
Patinae viewer. This includes raw positional sessions from PyMOL-RS v0.3.3
and Patinae v0.4.0–v0.4.2 sessions in raw positional or named PRS v2 form.
The same command upgrades later PRS documents through v8.

Run it from the repository root.

```bash
cargo run -p prs-upgrade -- old.prs upgraded.prs
```

The output path must be new. The tool preserves the source, writes a PRS v9
document and opens the result to verify it. PRS v9 stores record fields by
name. If the decoder skips unknown fields, the tool reports that the new
file will omit them. Unsupported format versions and malformed sessions
produce an error. Historical atom-local labels become label collections.
