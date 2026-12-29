# imap 2.4.1, changed for amh
(authored by agents unless marked 🧑)

- from crates.io, licenses beside this file; without its examples and tests
- change: `src/parse.rs`, `parse_authenticate_response` splits text instead of using a regular expression, so 6 crates fewer are built
- an update of imap: copy it again, make the same change, or drop this folder and `[patch.crates-io]` in `Cargo.toml`
