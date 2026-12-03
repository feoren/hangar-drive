---
title: Static shell verbs with AppliesTo (documentation excerpts)
type: source
tags: [windows, explorer, context-menu, aqs, registry]
sources: []
raw: raw/2026-12-03-shell-verb-appliesto-docs.md
url: https://learn.microsoft.com/en-us/windows/win32/shell/context-menu-handlers
retrieved: 2026-12-03
created: 2026-12-03
updated: 2026-12-03
---

# Static shell verbs with AppliesTo (documentation excerpts)

Excerpts from "Creating Shortcut Menu Handlers" (updated 2025-07-03) and "Using Advanced Query
Syntax programmatically" (updated 2025-10-03), read for the Explorer context menu.

## Key points

- `AppliesTo` holds an AQS condition evaluated on the item's properties; it decides whether a
  verb shows. It works only with fast properties (those the data source does not report as
  `SHCOLSTATE_SLOW`).
- AQS: canonical property names, an explicit operator, `AND`, `OR` and `NOT` in capitals; `AND`
  and `OR` bind from left to right, so each part of a longer condition needs parentheses. Values
  compare without regard to case. `:=` is "equal", `:~<` is "starts with" (example
  `System.FileName:~<"C++ Primer"`).
- `MultiSelectModel=Single` limits a verb to one selected item; without it a command line verb is
  `Document`, shown for up to 15 items.
- A verb's display text is a `REG_SZ` value of the verb key, so its language is whatever the
  writer put there.
- Not documented: whether `System.ItemPathDisplay` is a fast property for the file system folder,
  the longest `AppliesTo` value, and how a quote inside a quoted value is escaped.

## Significance for Hangar Drive

The basis of the condition in `src-tauri/src/explorer/menu.rs` (see
[[windows-explorer-integration]]). The undocumented points are why the owner checks the menu by
hand in Explorer before a release.
