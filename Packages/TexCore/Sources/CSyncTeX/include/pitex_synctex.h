/* In-process SyncTeX queries over the vendored upstream parser.
 * Each query returns the exact bytes `synctex view` / `synctex edit` print
 * between (and including) "SyncTeX result begin" and "SyncTeX result end",
 * or "" when the CLI would print no result block, so callers keep their
 * existing CLI-output parsers. Paths are UTF-8. A handle is not
 * thread-safe: callers serialize queries on one handle. */
#ifndef PITEX_SYNCTEX_H
#define PITEX_SYNCTEX_H

#ifdef __cplusplus
extern "C" {
#endif

typedef struct pitex_synctex pitex_synctex;

/* Parses `<output minus extension>.synctex(.gz)` completely; NULL if the
 * file is missing or unreadable. */
pitex_synctex *pitex_synctex_open(const char *output);
void pitex_synctex_close(pitex_synctex *handle);

/* `synctex view -i line:column:input -o output_label`. NULL only when out of memory. */
char *pitex_synctex_view(pitex_synctex *handle, const char *input, int line, int column, const char *output_label);
/* `synctex edit -o page:x:y:output_label`. NULL only when out of memory. */
char *pitex_synctex_edit(pitex_synctex *handle, int page, double x, double y, const char *output_label);
void pitex_synctex_free_text(char *text);

#ifdef __cplusplus
}
#endif
#endif
