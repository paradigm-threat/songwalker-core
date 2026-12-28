# Songwalker archive format

A `.swa` stores Songwalker source, an asset manifest, and embedded samples or pinned links. The existing `.sw` extension identifies plain source. The player prepares the song in memory with the same compiler used for plain source.

## Files and size

The complete download must be below 5,000,000 bytes. The builder tries to keep every supplied file embedded. If the archive exceeds the download or expanded byte budget, assets with explicit HTTPS links move out of the archive in descending order of compressed size. Source always stays embedded. An asset with a link carries its expected byte length and SHA-256 digest. The publishing tool reports a size error if it cannot meet the limit with the supplied links.

The archive's entry is a UTF-8 `.sw` file. Top-level `include("./parts/intro.sw");` loads another embedded Songwalker source at that point in the program. Paths resolve relative to the source file that includes them. Source paths are case-sensitive and contain ASCII letters, digits, dots, underscores, and hyphens separated by forward slashes. Each path segment must name a file or directory. The reader checks for include cycles, missing files, and the combined source byte limit.

## Version 1 byte layout

1. The bytes `53 57 41 01`, where the last byte is the version.
2. An unsigned 32-bit little-endian manifest length.
3. The UTF-8 JSON manifest with `entry` and ordered `files`.
4. One gzip member for each embedded file, in manifest order.

Each file entry contains `path`, `size` in bytes, `sha256`, and `storage`. Embedded storage is `{"embedded":{"packed_bytes":123}}`. Linked storage is `{"external":{"url":"https://example.org/sample.wav"}}`. Asset entries also contain `reference`, the local URL or absolute HTTPS URL by which a preset requests that asset. Linked assets resolve only through the URLs in the manifest. The SDK verifies linked bytes before handing them to the instrument loader.

Rust and WASM use the same limits. The manifest is at most 256 KiB, the archive contains at most 512 entries, and the declared embedded files expand to at most 32 MiB. Playback enforces a separate decoded sample limit.

## Convert older rest syntax

Choose **Tools and settings → Convert legacy song** in the editor or run
`songwalker_cli migrate-rests old.swa converted.swa`. The converter rewrites
explicit rest statements in the entry and included sources. The new archive
keeps the original embedded asset bytes, references, and pinned links.
