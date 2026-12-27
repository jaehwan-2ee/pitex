# CSyncTeX provenance

`upstream/` is the SyncTeX parser library from https://github.com/jlaurens/synctex
at commit `04cf8e3e8665ff203248d7af78ee1129afbc1b64` (2026-06-06, parser 1.31),
MIT licensed (`upstream/LICENSE`, and the notice at the top of each file).
Only the library files are vendored; the CLI (`synctex_main.c`) is not.

Local changes, each marked `pitex patch` in the source:

- `upstream/synctex_parser_utils.c`, `_synctex_base_name`: return early on an
  empty path. Upstream reads past the terminator when a `.synctex` carries an
  empty `Input:` name (found by fuzzing under AddressSanitizer).
- `upstream/synctex_parser_utils.c`, `_synctex_strip_last_path_extension`: scan
  UTF-8 bytes directly instead of calling ANSI `PathFindFileNameA` /
  `PathFindExtensionA` on Windows, which mis-paired trailing UTF-8 bytes
  (`0x80..0xBF`) with `.` or `\` under CJK code pages (CP949/936/950/932).
- `upstream/synctex_parser_utils.h`, `SYNCTEX_ARE_PATH_CHARACTERS_EQUAL`: use
  ASCII-only case folding on `unsigned char` instead of passing signed `char`
  UTF-8 bytes `>= 0x80` to `toupper()` (undefined behavior / locale variance).
- `upstream/synctex_parser.c`, `__synctex_replace_ref`: a corrupt file can put
  a form ref first (or last) in a sheet. Upstream then left the parent pointing
  at the ref it frees, a use-after-free that the TeX Live 2023 CLI also
  crashes on. The ref is now unlinked from the child and last slots too
  (`Fixtures/synctex/corrupt`).
- `upstream/synctex_parser.c`, `_synctex_post_process_proxy`: when such a ref
  is the last node of the last sheet, upstream walked past the root and read
  through NULL (the CLI segfaults too). The walk now stops at the root.
- `upstream/synctex_parser.c`, `__synctex_parse_sfi` and
  `_synctex_iterator_new`: preserve `x_handle` on refused handle allocations,
  free the detached child chain only on NULL return, and free `result` if
  iterator allocation is refused.
- `upstream/synctex_parser.c`, `__synctex_closest_deep_child_v2`: walk nested
  boxes iteratively via parent/child/sibling pointers so deeply nested boxes do
  not overflow the thread stack.
- `upstream/synctex_parser.c`, `_synctex_smallest_container_v2`: compute box
  areas in `long long`. Upstream uses `long`, which is 32 bits on Windows, so
  line-box areas overflowed there and inverse search picked the wrong box.
  On 64-bit Linux and macOS, `long long` and `long` are the same, so results
  there are unchanged. Windows now gets those answers too.

Valid files give byte-identical results to upstream on Linux and macOS.

pitex's own files:

- Allocation budget: `synctex_parser_local.h` routes the parser's
  `_synctex_malloc` through `pitex_synctex_malloc`, which charges each node to a
  per-call budget (16 MiB + 16 bytes per byte of `.synctex` text capped at
  128 MiB for a parse, with gzip ISIZE trailers bounded to 128x the compressed
  file size; 16 MiB + the parse's own use per query), and routes `gzread`
  through `pitex_synctex_gzread` to cap decompressed input bytes (max of 1 MiB
  and 128x the compressed size, up to 64 MiB). A corrupt file with cyclic form refs once grew the parser
  without end. It now fails in about 0.1 s, and the app falls back to the CLI
  (`Fixtures/synctex/corrupt/cyclic-form-ref`).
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
