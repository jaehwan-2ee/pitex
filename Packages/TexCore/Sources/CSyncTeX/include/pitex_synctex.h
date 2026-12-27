/* In-process SyncTeX queries over the vendored upstream parser.
 * Each query returns the exact bytes `synctex view` / `synctex edit` print
 * between (and including) "SyncTeX result begin" and "SyncTeX result end",
 * or "" when the CLI would print no result block, so callers keep their
 * existing CLI-output parsers. Paths are UTF-8. A handle is not
 * thread-safe: callers serialize queries on one handle. */
#ifndef PITEX_SYNCTEX_H
#define PITEX_SYNCTEX_H

#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct pitex_synctex pitex_synctex;

enum {
    PITEX_SYNCTEX_OPEN_OK = 0,
    PITEX_SYNCTEX_OPEN_FAILED = 1,
    PITEX_SYNCTEX_OPEN_BUDGET_EXCEEDED = 2,
};

/* Parses `<output minus extension>.synctex(.gz)` completely; NULL if the
 * file is missing, unreadable, or refused by the parser budget. */
pitex_synctex *pitex_synctex_open(const char *output);
/* Same as `pitex_synctex_open`, also writing a `PITEX_SYNCTEX_OPEN_*` status
 * to `*out_status` when non-NULL so callers can distinguish a budget refusal
 * from a missing or unreadable file. */
pitex_synctex *pitex_synctex_open_status(const char *output, int *out_status);
void pitex_synctex_close(pitex_synctex *handle);

/* `synctex view -i line:column:input -o output_label`. NULL only when out of memory. */
char *pitex_synctex_view(pitex_synctex *handle, const char *input, int line, int column, const char *output_label);
/* `synctex edit -o page:x:y:output_label`. NULL only when out of memory. */
char *pitex_synctex_edit(pitex_synctex *handle, int page, double x, double y, const char *output_label);
/* Every `Input:tag:name` record the parse kept, one per line. NULL only when out of memory. */
char *pitex_synctex_inputs(pitex_synctex *handle);
void pitex_synctex_free_text(char *text);

enum {
    PITEX_GUNZIP_OK = 0,
    PITEX_GUNZIP_OPEN_FAILED = 1,
    PITEX_GUNZIP_NOT_GZIP = 2,
    PITEX_GUNZIP_CORRUPT = 3,
    PITEX_GUNZIP_OOM = 4,
};

/* Decompresses a gzip file at `path` via zlib, rejecting plain (non-gzip) or
 * corrupt streams. When `max_bytes > 0`, stops after reading up to `max_bytes`
 * uncompressed bytes. Caller frees `*out_bytes` with `pitex_synctex_free_text`. */
int pitex_synctex_gunzip(const char *path, size_t max_bytes, char **out_bytes, size_t *out_len);

#ifdef __cplusplus
}
#endif
#endif
