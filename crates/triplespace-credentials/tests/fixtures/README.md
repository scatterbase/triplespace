# Fixtures

`award.json` and `status.json` are an Open Badges award and a Bitstring Status List credential
in the shape a registry writes (25 §5.1), written by hand; `proof.json` is a proof's options.

The `.nq` files are their canonical forms (`*.proof.nq` the options', read under the
document's contexts) as a second implementation gives them: [pyld](https://github.com/digitalbazaar/pyld)
2.0.4, `jsonld.normalize(doc, {"algorithm": "URDNA2015", "format": "application/n-quads"})`
with a document loader that answers from `../../contexts/`. `tests/vectors.rs` holds this crate
to the same bytes.

`mapped-award.json`, `mapped-achievement.json` and `mapped-status.json` are what this crate's
mapping builds (`tests/badge.rs` gives the values), and their `.nq` files are pyld's canonical
forms of them, made the same way: a term the mapping wrote that the contexts did not define
would be missing there.

`status-bits.json` holds status lists as Python 3.9 writes and reads them,
`"u" + base64.urlsafe_b64encode(gzip.compress(bits, mtime=0))` without padding: `encodedList`
has the bits in `set` set, the first bit being the highest of the first byte; `ours` is this
crate's encoding of the same bits, which Python's `gzip.decompress` read back to them when the
file was made; `short` is 800 bits and `huge` one byte more than a reader accepts.
