// The state filter above the folders and the column heads of the list (UX 6.3). The filter is a
// row of pressed buttons, one per state with its count; the heads label the list's columns and
// sort it by one of them. The rules (which folder is in which state, the order) live in
// listRules.ts; the chosen sort is a convenience of this window, kept in its local storage like
// the shown tab, and the filter is not kept at all, so a new window always shows every folder.

import { useCallback, useState } from "react";

import { LOCALES, useLanguage, useT, type MessageKey } from "../i18n";
import { SortArrowIcon } from "../ui/icons";
import {
  formatSort,
  nextSort,
  parseSort,
  STATE_FILTERS,
  type FolderSort,
  type FolderState,
  type SortKey,
  type StateCounts,
  type StateFilter,
} from "./listRules";

/** Where the window remembers the sort: per device, nothing to sync. */
const SORT_STORAGE_KEY = "hangar-drive.folderSort";

function readStoredSort(): FolderSort | null {
  try {
    return parseSort(window.localStorage.getItem(SORT_STORAGE_KEY));
  } catch {
    return null;
  }
}

function storeSort(sort: FolderSort | null): void {
  try {
    const text = formatSort(sort);
    if (text === null) window.localStorage.removeItem(SORT_STORAGE_KEY);
    else window.localStorage.setItem(SORT_STORAGE_KEY, text);
  } catch {
    // Storage blocked: the next window starts in the list's own order, nothing else is lost.
  }
}

/** The sort of the list, read from and kept in this window's storage. */
export function useFolderSort(): [FolderSort | null, (sort: FolderSort | null) => void] {
  const [sort, setSort] = useState(readStoredSort);
  const change = useCallback((next: FolderSort | null) => {
    setSort(next);
    storeSort(next);
  }, []);
  return [sort, change];
}

const FILTER_LABEL: Readonly<Record<StateFilter, MessageKey>> = {
  all: "filter.all",
  syncing: "filter.syncing",
  done: "filter.done",
  needsYou: "filter.needsYou",
  waiting: "filter.waiting",
};

/** What the list says when the chosen filter leaves no folder. */
export const FILTER_EMPTY: Readonly<Record<FolderState, MessageKey>> = {
  syncing: "filter.empty.syncing",
  done: "filter.empty.done",
  needsYou: "filter.empty.needsYou",
  waiting: "filter.empty.waiting",
};

/** The id of a filter's button, so the window can put the focus back on "All". */
export function filterElementId(base: string, filter: StateFilter): string {
  return `${base}-filter-${filter}`;
}

/**
 * The filter bar: "All" and one button per state with how many folders it holds. The pressed one
 * is the shown filter; pressing it again shows all. A state without folders stays in its place
 * (the bar never shifts under the pointer) but is muted and does nothing.
 */
export function StateFilterBar({
  idBase,
  filter,
  counts,
  alertTone,
  onChange,
}: {
  readonly idBase: string;
  readonly filter: StateFilter;
  readonly counts: StateCounts;
  /** The tone of the "needs you" mark: red with an error among them, yellow for questions. */
  readonly alertTone: "ask" | "error" | null;
  readonly onChange: (filter: StateFilter) => void;
}) {
  const t = useT();
  const language = useLanguage();
  const number = new Intl.NumberFormat(LOCALES[language]);
  return (
    <div className="state-filter" role="group" aria-label={t("filter.label")}>
      {STATE_FILTERS.map((id) => {
        const pressed = filter === id;
        const count = counts[id];
        const idle = id !== "all" && count === 0 && !pressed;
        const label = t(FILTER_LABEL[id]);
        const tone =
          id === "syncing"
            ? "busy"
            : id === "done"
              ? "ok"
              : id === "needsYou"
                ? (alertTone ?? "ask")
                : "quiet";
        return (
          <button
            key={id}
            id={filterElementId(idBase, id)}
            type="button"
            className="filter-chip"
            aria-pressed={pressed}
            aria-disabled={idle || undefined}
            // The count is part of the name, so it is read with the state, not as a lone number.
            aria-label={id === "all" ? undefined : `${label}, ${t("main.folderCount", { count })}`}
            title={id === "waiting" ? t("filter.waiting.title") : undefined}
            onClick={() => {
              if (!idle) onChange(id);
            }}
          >
            {id !== "all" && <span className="filter-mark" data-tone={tone} aria-hidden="true" />}
            <span className="filter-label">{label}</span>
            {id !== "all" && <span className="filter-count">{number.format(count)}</span>}
          </button>
        );
      })}
    </div>
  );
}

const COLUMN_LABEL: Readonly<Record<SortKey, MessageKey>> = {
  name: "sort.name",
  size: "sort.size",
  state: "sort.state",
};

const COLUMN_HINT: Readonly<Record<SortKey, MessageKey>> = {
  name: "sort.name.by",
  size: "sort.size.by",
  state: "sort.state.by",
};

const SORTED_TEXT: Readonly<Record<SortKey, Readonly<Record<"asc" | "desc", MessageKey>>>> = {
  name: { asc: "sort.name.asc", desc: "sort.name.desc" },
  size: { asc: "sort.size.asc", desc: "sort.size.desc" },
  state: { asc: "sort.state.asc", desc: "sort.state.desc" },
};

/** The sentence for a sort ("Size, sorted largest first"), or the list's own order. */
export function sortText(sort: FolderSort | null, t: (key: MessageKey) => string): string {
  return sort === null ? t("sort.default") : t(SORTED_TEXT[sort.key][sort.direction]);
}

/**
 * The heads of the list's columns, in line with the rows below: the name, the size and the state.
 * A click sorts by the column, the second turns the order around, the third gives the list its
 * own order back. The sorted column shows an arrow; its name says the order in words (a list has
 * no table semantics for `aria-sort`), and a polite status reads the new order once.
 */
export function ColumnHeads({
  sort,
  onSort,
}: {
  readonly sort: FolderSort | null;
  readonly onSort: (sort: FolderSort | null) => void;
}) {
  const t = useT();
  const [said, setSaid] = useState("");
  const head = (key: SortKey) => {
    const sorted = sort?.key === key ? sort : null;
    const name = sorted === null ? t(COLUMN_LABEL[key]) : sortText(sorted, t);
    return (
      <button
        type="button"
        className={`column-head is-${key}`}
        data-sorted={sorted?.direction}
        aria-label={name}
        title={sorted === null ? t(COLUMN_HINT[key]) : name}
        onClick={() => {
          const next = nextSort(sort, key);
          onSort(next);
          setSaid(sortText(next, t));
        }}
      >
        <span className="column-label">{t(COLUMN_LABEL[key])}</span>
        {sorted !== null && <SortArrowIcon size={14} className="column-arrow" />}
      </button>
    );
  };
  return (
    <div className="folder-columns" role="group" aria-label={t("sort.label")}>
      <div className="folder-columns-main">
        {head("name")}
        {/* In reading order, so Tab moves from left to right like the eye. */}
        <span className="folder-columns-end">
          {head("size")}
          {head("state")}
        </span>
      </div>
      <span className="row-menu-spacer" aria-hidden="true" />
      <span className="sr-only" role="status">
        {said}
      </span>
    </div>
  );
}
