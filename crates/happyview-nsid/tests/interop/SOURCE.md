# Interop corpus provenance

Copied verbatim from `bluesky-social/atproto`, path
`interop-test-files/syntax/nsid_syntax_{valid,invalid}.txt`, on 2026-08-14.

Do not hand-edit. To refresh, re-download from upstream and run the test suite;
a diff in behaviour is the signal this crate needs updating, not the corpus.

The `@happyview/nsid` package in
[happyproto/happyview-js](https://github.com/happyproto/happyview-js) vendors the
same two files in `packages/nsid/tests/interop/`. They must stay byte-identical:
that repo's `nsid corpus` workflow compares them every week, so refresh both
copies together.
