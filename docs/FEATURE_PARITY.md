# Feature parity: gpdfview vs qpdfview

**Audit date:** 2026-11-26
**Source of truth:** this matrix supersedes the older root-level matrix and historical sprint notes.
**Scope note:** statuses describe source-level evidence in the current checkout. `IMPLEMENTADO` means a code path exists for the feature; it does not imply full user-interface, regression, performance or backend validation. Runtime verification is still required.

## Status definitions

- **IMPLEMENTADO** — implementation exists and the basic behavior is represented in source/tests.
- **PARCIAL** — a meaningful implementation exists, but feature scope, integration or validation is incomplete.
- **AUSENTE** — no implementation path was found in the inspected repository.
- **COM PROBLEMAS** — the feature exists, but a correctness/integration defect was found.
- **NÃO APLICÁVEL** — deliberately outside the declared PDF-focused product scope; this status must be an explicit product decision.

## Core viewing and navigation

| qpdfview capability / expected behavior | gpdfview status | Evidence in gpdfview | Remaining work |
|---|---|---|---|
| Open a local PDF | IMPLEMENTADO | `src/app.rs`, `src/document_actions.rs`, `src/engine.rs` | Runtime tests with invalid, protected and inaccessible files |
| Open multiple PDFs in separate tabs through file picker | IMPLEMENTADO | `src/document_actions.rs::show_open_dialog` uses `open_multiple`; `src/document_tabs.rs` | Worker initialization failures now appear in Portuguese in the status bar; verify many-file selection and tab activation |
| Open multiple files from a GApplication open request | IMPLEMENTADO | `src/app.rs::run` iterates the supplied `files` and opens each local PDF in a tab | Worker initialization failures now appear in the status bar; verify multiple files and mixed valid/unsupported paths from the desktop launcher |
| Tabbed documents | IMPLEMENTADO | `src/document_tabs.rs`, `src/document_actions.rs`, `src/window.rs` resolve the active controller for shared actions and use one shared print handler; tab close tooltip is localized | Verify close, reopen, print and sidebar behavior across several live tabs |
| Reorder tabs and close correct document | IMPLEMENTADO | `src/document_tabs.rs` keys tab metadata and controllers by stable notebook page identity | Exercise drag reorder followed by close and restore in the GUI |
| Page navigation and page-number entry | IMPLEMENTADO | `src/navigation.rs`, `src/window.rs`, `src/app.rs`, `src/rendering.rs` | A dedicated empty-state indicator shows an em dash when no document is open or the initial PDF render fails; GUI boundary tests and invalid input handling remain |
| Zoom in/out and custom zoom value | IMPLEMENTADO | `src/navigation.rs`, `src/window.rs` | High-DPI and rapid zoom regression tests |
| Fit width / fit page | IMPLEMENTADO | `src/layout.rs`, `src/navigation.rs` | Mixed page sizes and viewport changes |
| Page rotation | IMPLEMENTADO | `src/navigation.rs`, `src/viewer_state.rs` | Verify all layout modes and per-document restore |
| Single-page layout | IMPLEMENTADO | `src/viewer_state.rs`, `src/window.rs` | Visual/runtime verification |
| Continuous scrolling | PARCIAL | `src/viewer_state.rs`, `src/window.rs`, `src/rendering.rs`, render cache/prefetch paths | Canvas height expands to the full document in continuous mode; leaving it restores page-sized canvas and resets the old scroll offset; each surface is clipped to page bounds; verify mixed page sizes and scroll anchoring |
| Two-page/facing-page layout | PARCIAL | `LayoutMode::TwoPage`, `src/window.rs` | Verify odd/even page alignment, mixed page dimensions and RTL policy |
| Document properties | PARCIAL | `src/dialogs.rs`, `src/engine.rs`, `src/sidebar.rs`, `src/app.rs` | PDF metadata, page count/version, file size/path, modal and auxiliary panel are implemented; both reading paths run off the GTK thread and report worker interruption, while the panel ignores stale results; security, page dimensions and font details remain absent |

## Search, navigation panels and document state

| Capability | gpdfview status | Evidence in gpdfview | Remaining work |
|---|---|---|---|
| Search text in current page | IMPLEMENTADO | `src/engine.rs::find_text_rectangles_in_page` | Current UI actually performs whole-document search; make wording precise |
| Search across full document | IMPLEMENTADO | `src/engine.rs::find_text_rectangles_in_document_cancellable`, `src/rendering.rs` worker, generation/path/query validation and bounded results | Preserve partial results and stress tests for very large documents |
| Navigate next/previous search result | IMPLEMENTADO | `src/rendering.rs`, `src/app.rs`, `src/viewer_state.rs` | Cross-tab focus and stale query cancellation |
| Highlight search results | IMPLEMENTADO | `src/viewer_state.rs`, `src/window.rs` | Visual tests for multiple matches and page changes |
| Thumbnail page navigator | PARCIAL | `src/sidebar.rs` bounded thumbnail workers and `src/engine.rs::render_page_thumbnail_cancellable`, separate 24 MiB cache | Typing a page number starts the visible block there; paging controls hide when unavailable; empty text wraps and resets horizontal scroll so the message remains fully visible when a PDF closes or none is open; full-list virtualization and GUI verification remain |
| PDF outline/bookmarks | PARCIAL | `src/engine.rs::document_outline_cancellable`, `src/sidebar.rs` asynchronous generation-aware loading | Only Go-To destinations become navigable; worker termination now replaces the loading row with a clear message; nested/edge-case behavior still needs verification |
| Recent documents | IMPLEMENTADO | `src/session.rs`, empty state | Error handling, eviction tests and inaccessible-file UX |
| Persist page, zoom and rotation per document | IMPLEMENTADO | `src/session.rs`, `src/app.rs` | The configured default layout is authoritative on open; page, zoom and rotation restore per file; atomic writes, versioned storage and file identity/invalidation remain |
| Restore every previously open tab/session | PARCIAL | `src/session.rs`, `src/app.rs` | Current startup restore is centered on the last document, not a full multi-tab session |
| Settings for default layout, theme, thumbnail size, reopen-last-document and zoom step | IMPLEMENTADO | `src/session.rs`, `src/dialogs.rs`, `src/navigation.rs` | Zoom values are clamped to 0.05–1.0; non-finite persisted values fall back safely and invalid UI input is rejected; save errors now use a Portuguese message with the system detail; schema versioning remains |
| Configurable keyboard shortcuts | PARCIAL | `src/keyboard.rs`, `src/dialogs.rs`, `src/session.rs`, `src/window.rs`, `src/app.rs` | All 12 mapped actions have editable fields; empty, invalid and duplicate combinations are rejected; matching distinguishes Ctrl/Alt/Shift/Meta/Super/Hyper and requires the exact modifier set; changed shortcuts suppress their former primary binding; menu hints refresh when settings are saved. Runtime behavior still needs GUI verification |
| Configurable toolbars | AUSENTE | No equivalent model/UI found | Add action model and persistence if desired |

## Printing and document formats

| Capability | gpdfview status | Evidence in gpdfview | Remaining work |
|---|---|---|---|
| Send original PDF to CUPS (`lp`) | PARCIAL | `src/printing.rs::submit_to_cups`, `src/rendering.rs` | Uses default destination; status messages for print submission and fallback are localized, and worker disconnection restores the button and reports failure; no printer chooser; backend compatibility and real jobs unverified |
| Rendered-PDF fallback using Poppler/Cairo | PARCIAL | `src/printing.rs::render_for_printing` | PDF page loading/dimension errors use Portuguese messages; verify output page dimensions, memory behavior and double-scaling risk |
| Select page range and copies | IMPLEMENTADO | `src/printing.rs`, print dialog in `src/app.rs` | Validate against actual printers/IPP backends |
| Printer selection, paper size, advanced media/quality | AUSENTE | No complete printer destination/media selection flow found | Integrate printer capabilities from CUPS/GTK print APIs |
| PDF annotations | AUSENTE | No annotation editing path found | Decide scope and Poppler/backend feasibility |
| Interactive PDF forms | AUSENTE | No form interaction/editing path found | Technical spike and security/accessibility assessment |
| SyncTeX | AUSENTE | No SyncTeX integration found | Optional extension after core stability |
| DjVu/PostScript backends or plugins | AUSENTE | No additional document backend/plugin layer found | Either explicitly exclude from product scope or define a backend abstraction |
| Command-line open at a specified page / qpdfview-style `file#page` | AUSENTE | No equivalent CLI parser found in inspected source | Add if workflow parity requires it |

## Reliability, performance and security

| Capability / quality requirement | gpdfview status | Evidence | Remaining work |
|---|---|---|---|
| On-demand page rendering worker | IMPLEMENTADO | `src/engine.rs::PdfRenderer` | Verify worker shutdown, cancellation and multiple documents |
| Bounded page cache | IMPLEMENTADO | `src/cache.rs`, `src/app.rs` (128 MiB cap) | Measure cache hit rate and memory pressure |
| Separate thumbnail cache | IMPLEMENTADO | `src/sidebar.rs` (24 MiB cap) | Async generation and virtualization |
| Prefetch adjacent pages | IMPLEMENTADO | `src/engine.rs` pending/prefetch queue | Tune with measurement; prevent wasted work under rapid navigation |
| Poppler concurrency contract | PARCIAL | `src/poppler_lock.rs`, `src/engine.rs` | Renderer, search, thumbnail, outline and properties operations hold the global lock while using Poppler objects; review all remaining helper paths and document destruction/ownership |
| Search/thumbnail/outline not blocking GTK | PARCIAL | `src/rendering.rs`, `src/sidebar.rs` use workers, generation checks and bounded thumbnail concurrency | Add incremental search/progress and stress-test cancellation and worker pressure |
| Robust persistence and surfaced I/O errors | PARCIAL | `src/session.rs::try_persist_session_file` uses temporary files, sync and atomic rename; settings save returns errors to `src/dialogs.rs` | Other session writes still log failures instead of surfacing them; schema versioning and recovery tests remain |
| Print scaling behavior | PARCIAL | `src/printing.rs` applies scale to direct CUPS submission; fallback PDF embeds the scale and resets CUPS scaling to 100% | Verify orientation, scale and geometry on supported CUPS/IPP backends |
| Robust input validation | IMPLEMENTADO | `src/engine.rs::validate_pdf_path`, shared by Poppler and print fallback | Add password flow and hostile-resource corpus |
| Benchmark first-visible-page latency and app RSS | PARCIAL | `scripts/benchmark.sh` samples the real application process, RSS and visible window when xdotool can identify it | Current Wayland session reports `process-live-no-window`; add compositor-level presentation instrumentation |
| PDF password prompt | AUSENTE | Loading paths pass no password to `Document::from_file` | Implement secure password flow if required |
| Handling malformed PDFs and resource limits | PARCIAL | Some errors are returned, but comprehensive hostile-file/resource tests are absent | Fuzz/safety tests, limits and robust error UX |

## UI parity follow-up — 2026-11-26

| Area | Current implementation | Remaining validation |
|---|---|---|
| Menus | Hamburger menu with a flat, lean item list in Portuguese (open, recents, print, search, go to page, layouts, fit, zoom row, panels, close, settings, about, quit), document-aware sensitivity and shortcut hints; embedded Tabler icons, one per action | Check menu geometry and action feedback in a running GTK session |
| Reading layout | Dark canvas, light page, Portuguese tooltips, status messages, error feedback and empty/loading states, left thumbnail panel, auxiliary panels, and bottom search bar | Layout button label follows the saved document mode; both side panels use draggable GTK paned dividers; compare screenshots at the reference's approximate 1360 × 725 size and 50% zoom |
| Auxiliary panels | Sumário e detalhes do documento, em português | Largura mínima legível nos dois painéis; validar em janela estreita |
| Preferences | Separate document-view and keyboard-shortcut categories; Portuguese layout choices; validation for shortcut conflicts; menu labels update after saving | Exercise save/cancel and verify updated labels and key actions in a running app |

The visual review in [`UI_REFERENCE.md`](UI_REFERENCE.md) is source-based and maps reference states to implementation files. It is not a pixel comparison or a manual application run.

## qpdfview reference scope

The comparison uses qpdfview's published Debian AppStream feature metadata and manual as a public feature reference. Those list document tabs, outline/properties/thumbnail panels, zoom/rotation/fit modes, continuous/multi-page display, fullscreen/presentation, search, persistent per-file settings, configurable shortcuts/toolbars, and optional integrations such as SyncTeX and additional document types. Not every qpdfview extension needs to be part of gpdfview's initial scope; product scope should be explicit.

References:

- <https://appstream.debian.org/trixie/main/metainfo/qpdfview.html>
- <https://www.gsp.com/cgi-bin/man.cgi?section=1&topic=QPDFVIEW>
- <https://packages.debian.org/sid/qpdfview>

For technical defects and priorities, see [`PROJECT_AUDIT.md`](PROJECT_AUDIT.md). For the ordered work sequence, see [`IMPLEMENTATION_PLAN.md`](IMPLEMENTATION_PLAN.md).
