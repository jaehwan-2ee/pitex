# CSyncTeX provenance

`upstream/` is the SyncTeX parser library from https://github.com/jlaurens/synctex
at commit `04cf8e3e8665ff203248d7af78ee1129afbc1b64` (2026-06-06, parser 1.31),
MIT licensed (`upstream/LICENSE`, and the notice at the top of each file).
Only the library files are vendored; the CLI (`synctex_main.c`) is not.

One local change, in `upstream/synctex_parser_utils.c` (`_synctex_base_name`):
an early return for an empty path, which upstream reads past its terminator
when a `.synctex` file carries an empty `Input:` name. Found by mutation
fuzzing under AddressSanitizer. Every other file is byte-identical to upstream.

pitex's own files:

- `synctex_parser_local.h` is the embedding header upstream includes under
  `SYNCTEX_USE_LOCAL_HEADER`. It leaves `HAVE_SETLOCALE` undefined, because
  upstream would switch the process-wide `LC_NUMERIC` while parsing, and on
  Windows it routes `gzopen` to a UTF-8 path wrapper.
- `pitex_synctex.c` and `include/pitex_synctex.h` are the query shim that
  Linux, Windows (Rust, `Linux/crates/synctex-core`) and macOS (Swift,
  `SyncTeXCore`) share. It prints the same records as `synctex view` and
  `synctex edit`, under a thread-local "C" locale.

To update, replace `upstream/` with the new upstream files, reapply the patch
above, then run `python3 Tools/synctex-corpus.py --check` and the
`native_golden` tests. Both must still match the CLI byte for byte.
