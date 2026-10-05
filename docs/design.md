# Design notes

## Why the DNS protocol is hand-written

DNS messages are simple enough to implement completely, and doing so is the
point of the project: every byte Crivo reads from the network goes through
code that is understood, tested and fuzzed here. A hand-written parser also
keeps `crivo-proto` free of I/O and of dependencies other than `thiserror`.

hickory-proto is used only in tests, as a reference implementation to compare
against.

## Parsing untrusted input safely

- **No panics.** Clippy denies `unwrap`, `expect`, `panic!` and slice indexing
  in the library. Every read goes through a bounds-checked `Reader` that
  returns `Error::Truncated` instead of reading past the end.
- **Counts are not trusted.** The header says how many records follow, but
  the parser never preallocates from those counts. A message that claims
  65,535 answers and contains none fails with `Truncated`, without allocating
  memory for 65,535 records.
- **Record data is checked against its declared length.** A record whose
  decoded data is shorter or longer than its `RDLENGTH` is rejected, so a
  record cannot read into its neighbour.

## Name compression

A compressed name ends with a 2-byte pointer to an earlier offset in the
message where the rest of the name is written.

**Reading.** A pointer loop (a pointer that leads back to itself) would make
a naive parser spin forever. Crivo requires every pointer to point *strictly
before the start of the segment it was found in*. Positions can therefore only
decrease, so a chain of pointers always ends. The 255-byte name limit is
enforced across pointers too.

**Writing.** The writer keeps a map from every name suffix it has written to
its offset. Each new name is written label by label until the remaining
suffix is already in the map, and then a pointer replaces the rest. The map is
case-exact, so a parse/serialize round trip never changes the case of a name.
Offsets that do not fit in 14 bits are not recorded.

Only the RFC 1035 record types (NS, CNAME, SOA, PTR, MX) are compressed.
Other types are kept as raw bytes, which is safe because newer types are not
allowed to contain compressed names (RFC 3597 section 4).

## Section counts

`Header` holds only the ID and flags. The four section counts are derived
from the section lengths when serializing, so they can never disagree with
the data.
