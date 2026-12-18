# Fixtures

`award.json` and `status.json` are an Open Badges award and a Bitstring Status List credential
in the shape a registry writes (25 §5.1), written by hand; `proof.json` is a proof's options.

The `.nq` files are their canonical forms (`*.proof.nq` the options', read under the
document's contexts) as a second implementation gives them: [pyld](https://github.com/digitalbazaar/pyld)
2.0.4, `jsonld.normalize(doc, {"algorithm": "URDNA2015", "format": "application/n-quads"})`
with a document loader that answers from `../../contexts/`. `tests/vectors.rs` holds this crate
to the same bytes.
