# coseva implementation notes

This document records changeable internal mechanisms that implement contracts
described in [`DESIGN.md`](DESIGN.md). Callers must not depend on these details
remaining fixed across releases; maintainers may replace them as long as the
observable guarantees in [`DESIGN.md`](DESIGN.md) continue to hold.

## Header name lookup

Name lookup resists crafted input.
The default lookup is an unkeyed table with a fixed probe limit, because
`no_std` builds have no randomness source for keyed hashing.
If a header row exceeds that probe limit or repeats a name, lookup switches to a
sorted index.
The sorted index takes `O(n log n)` time to build and `O(log n)` time per lookup
regardless of hash collisions.

## Index integrity and safe replacement

Index checksums are unkeyed `xxh3_128` digests that catch accidental corruption,
not deliberate tampering.
The entries checksum covers the header checksum so the header of one index
cannot pair with the entries of another.
The crate currently reads and writes only index format version 11 and rejects
any other version.

Before its first parser, `CsvIndexReader` checks that the checksums, position
order, and block directory are intact.

To save an index safely, the crate writes to a new temporary file in the same
directory with `create_new` and Unix mode `0600`.
It then syncs that file and renames it over the target.
The rename replaces a link at the target instead of following it, and a failed
write leaves the old index intact.
