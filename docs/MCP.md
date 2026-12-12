# Assistant access (MCP)

`drawcraft-cli mcp` lets an assistant that speaks the Model Context Protocol read a notebook
library and add to it. It talks over standard input and output (JSON-RPC 2.0, one message per
line, protocol `2025-06-18`). It opens no network port.

```
drawcraft-cli mcp --automation-read-root <folder> [--automation-write-root <folder>]
```

- The server only opens libraries inside the read folder. It only changes libraries that are also
  inside the write folder; without `--automation-write-root` nothing can be changed.
- A tool names a library with `library`, a path relative to the read folder (default: the read
  folder itself). `..`, absolute paths, drive letters and links are refused.
- Close DrawCraft while the server writes to a library. The server reads the files again when they
  changed, but two programs saving at the same moment can overwrite each other.

## Tools

| Tool | What it does |
|---|---|
| `list_notebooks` | Titles, ids and page counts |
| `read_page` | Typed text and flashcards of a page, and what else is on it |
| `search_notes` | Words in typed text, PDF text, recognized text and flashcards |
| `create_flashcards` | Up to 50 cards, optionally linked to a page |
| `append_text` | A text box under the text of a page (up to 5,000 characters) |
| `undo_last_change` | Takes back the server's last change |

`undo_last_change` works while the server runs, and only until it writes to another notebook.
Handwriting is not readable: the server reports the number of strokes on a page.

Limits: 120 tool calls a minute, 1 MiB per message, 100 search hits.