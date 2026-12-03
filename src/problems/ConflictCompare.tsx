// Both versions of a conflict side by side (UX 7.1, "Vergleichen"): texts line by line with the
// lines that differ marked, images at one scale. Each side has "Keep this one", the same action
// as in the list, bound to what was shown: the backend refuses when a version changed since, and
// the view compares again. The backend reads both contents for the conflict; texts are shown as
// text nodes only, never as markup, and invisible characters as their codes. A narrow window
// puts the versions one under the other.

import { useEffect, useId, useMemo, useState, type CSSProperties } from "react";

import type { ConflictGroup, ConflictVersion, ShownVersions } from "../backend/types";
import { pieces } from "../domain/invisible";
import type { DiffLine } from "../domain/lineDiff";
import { compareTexts } from "../domain/textCompare";
import { displayName, useLanguage, useT } from "../i18n";
import { useBackend, useNow } from "../ui/backendContext";
import { Feedback, Loading } from "../ui/parts";
import { errorText, useAction, useLoad, type Action } from "../ui/useAsync";
import { versionLine } from "./conflictText";

/** Below this width the versions stand one under the other. */
const NARROW = "(max-width: 700px)";

function useNarrow(): boolean {
  const [narrow, setNarrow] = useState(() => window.matchMedia(NARROW).matches);
  useEffect(() => {
    const media = window.matchMedia(NARROW);
    const update = () => {
      setNarrow(media.matches);
    };
    media.addEventListener("change", update);
    return () => {
      media.removeEventListener("change", update);
    };
  }, []);
  return narrow;
}

interface Props {
  readonly group: ConflictGroup;
  readonly titleId: string;
  /** A version was kept; `undo` is its undo token, if the backend gave one. */
  readonly onKept: (undo: string | null) => void;
  readonly onBack: () => void;
}

export function ConflictCompare({ group, titleId, onKept, onBack }: Props) {
  const t = useT();
  const backend = useBackend();
  const action = useAction();
  const pickId = useId();
  const original = group.versions.find((version) => version.original) ?? group.versions[0];
  const copies = group.versions.filter((version) => version !== original);
  const [pickedId, setPickedId] = useState(copies[0]?.id ?? "");
  // The one copy shown: loaded, named in the heads and sent back with "Keep this one".
  const other = copies.find((copy) => copy.id === pickedId) ?? copies[0];
  const otherId = other?.id ?? "";
  const [loaded, reload] = useLoad(
    () => backend.compareConflict(group.id, otherId),
    [backend, group.id, otherId],
  );
  const [changed, setChanged] = useState(false);

  const keep = (version: ConflictVersion) => {
    if (loaded.status !== "ready" || loaded.data.kind === "unavailable" || !other) return;
    const expected: ShownVersions = {
      copies: copies.map((copy) => copy.id),
      compared: {
        original: loaded.data.stamps.original,
        other: { id: other.id, stamp: loaded.data.stamps.other },
      },
    };
    void action.run(async () => {
      const kept = await backend.keepConflictVersion(group.id, version.id, expected);
      if (kept.ok) {
        onKept(kept.value.undoToken || null);
        return;
      }
      setChanged(true);
      reload();
    });
  };

  return (
    <>
      <div className="view-head">
        <h2 id={titleId} className="dialog-title" tabIndex={-1} data-autofocus>
          {t("conflict.compareTitle")}
        </h2>
        {copies.length > 1 && (
          <div className="compare-pick">
            <label htmlFor={pickId} className="field-label">
              {t("conflict.compareWith")}
            </label>
            <select
              id={pickId}
              className="select"
              value={otherId}
              onChange={(event) => {
                setPickedId(event.target.value);
                setChanged(false);
              }}
            >
              {copies.map((copy) => (
                <option key={copy.id} value={copy.id}>
                  {displayName(copy.name)}
                </option>
              ))}
            </select>
          </div>
        )}
      </div>
      <div className="view-body">
        {action.error !== null && <Feedback tone="error">{errorText(action.error, t)}</Feedback>}
        {changed && <Feedback tone="info">{t("conflict.compareChanged")}</Feedback>}
        {loaded.status === "loading" && <Loading />}
        {loaded.status === "failed" && (
          <Feedback tone="error">{errorText(loaded.error, t)}</Feedback>
        )}
        {loaded.status === "ready" && original && other && (
          <>
            {loaded.data.kind === "unavailable" && (
              <div className="compare-unavailable">
                <p>
                  {t(
                    loaded.data.reason === "gone"
                      ? "conflict.compareGone"
                      : loaded.data.reason === "tooLarge"
                        ? "conflict.compareTooLarge"
                        : "conflict.compareUnsupported",
                  )}
                </p>
                {loaded.data.reason !== "gone" && (
                  <button
                    type="button"
                    className="button secondary small"
                    disabled={action.pending}
                    onClick={() => {
                      void action.run(() => backend.openConflict(group.id));
                    }}
                  >
                    {t("conflict.openBoth")}
                  </button>
                )}
              </div>
            )}
            {loaded.data.kind === "text" && (
              <TextSides
                versions={[original, other]}
                texts={[loaded.data.original, loaded.data.other]}
                action={action}
                onKeep={keep}
              />
            )}
            {loaded.data.kind === "image" && (
              <ImageSides
                versions={[original, other]}
                urls={[loaded.data.original, loaded.data.other]}
                action={action}
                onKeep={keep}
              />
            )}
          </>
        )}
      </div>
      <div className="dialog-actions">
        <button type="button" className="button secondary" onClick={onBack}>
          {t("conflict.compareBack")}
        </button>
      </div>
    </>
  );
}

type Pair<T> = readonly [T, T];

interface SidesProps {
  readonly versions: Pair<ConflictVersion>;
  readonly action: Action;
  readonly onKeep: (version: ConflictVersion) => void;
}

/** Name, device, time and size of one version, and its "Keep this one". */
function SideHead({
  version,
  action,
  onKeep,
}: {
  readonly version: ConflictVersion;
  readonly action: Action;
  readonly onKeep: (version: ConflictVersion) => void;
}) {
  const t = useT();
  const language = useLanguage();
  const now = useNow();
  const id = useId();
  return (
    <div className="compare-head">
      <span id={id} className="version-text">
        <span className="version-name bidi-name">{displayName(version.name)}</span>
        <span className="version-sub">{versionLine(version, language, now, t)}</span>
      </span>
      <button
        type="button"
        className="button secondary small"
        aria-describedby={id}
        disabled={action.pending}
        onClick={() => {
          onKeep(version);
        }}
      >
        {t("conflict.keepThis")}
      </button>
    </div>
  );
}

function Line({ line, differs }: { readonly line: DiffLine | null; readonly differs: boolean }) {
  if (!line) return <div className="diff-cell diff-gap" aria-hidden="true" />;
  return (
    <div className={differs ? "diff-cell diff-changed" : "diff-cell"}>
      <span className="diff-number" aria-hidden="true">
        {line.number}
      </span>
      <span className="diff-text" dir="auto">
        {pieces(line.text).map((piece, index) =>
          piece.kind === "text" ? (
            piece.text
          ) : (
            <span key={index} className="diff-invisible">
              {piece.code}
            </span>
          ),
        )}
      </span>
    </div>
  );
}

function TextSides({
  versions,
  texts,
  action,
  onKeep,
}: SidesProps & { readonly texts: Pair<string> }) {
  const t = useT();
  const narrow = useNarrow();
  const [left, right] = texts;
  const compared = useMemo(() => compareTexts(left, right), [left, right]);
  const { diff } = compared;
  const said = {
    none: () => t("conflict.compareSame"),
    lines: () => t("conflict.compareDiff", { count: diff.changed }),
    bom: () => t("conflict.compareBom"),
    lineEnds: () => t("conflict.compareLineEnds"),
    bomAndLineEnds: () => t("conflict.compareBomAndLineEnds"),
  }[compared.difference]();
  const summary = (
    <>
      <p className="compare-summary" role="status">
        {said}
      </p>
      {compared.invisible && <p className="compare-hint">{t("conflict.compareInvisible")}</p>}
    </>
  );

  if (narrow) {
    return (
      <>
        {summary}
        {versions.map((version, side) => (
          <section key={version.id} className="compare-side">
            <SideHead version={version} action={action} onKeep={onKeep} />
            <div className="diff">
              {diff.rows.map((row, index) => {
                const line = side === 0 ? row.left : row.right;
                return line && <Line key={index} line={line} differs={!row.same} />;
              })}
            </div>
          </section>
        ))}
      </>
    );
  }
  return (
    <>
      {summary}
      <div className="compare-heads">
        {versions.map((version) => (
          <SideHead key={version.id} version={version} action={action} onKeep={onKeep} />
        ))}
      </div>
      <div className="diff diff-split">
        {diff.rows.map((row, index) => (
          <div key={index} className="diff-row">
            <Line line={row.left} differs={!row.same} />
            <Line line={row.right} differs={!row.same} />
          </div>
        ))}
      </div>
    </>
  );
}

interface Size {
  readonly width: number;
  readonly height: number;
}

/**
 * Both images at one scale: each takes its share of the wider one's width, and the canvas of
 * each side is as wide as the wider image at most (no enlargement), as wide as its column, and
 * low enough that the taller image fits 60 % of the window's height.
 */
export function imageScale(sizes: Pair<Size | null>): {
  readonly canvas: string | undefined;
  readonly widths: Pair<string | undefined>;
} {
  const [a, b] = sizes;
  if (!a || !b || a.width === 0 || b.width === 0) {
    return { canvas: undefined, widths: [undefined, undefined] };
  }
  const widest = Math.max(a.width, b.width);
  // The height each image has at a canvas as wide as the widest image.
  const tallest = Math.max(a.height, b.height);
  const share = (size: Size) => `${String((size.width / widest) * 100)}%`;
  return {
    canvas: `min(100%, ${String(widest)}px, calc(60vh * ${String(widest / Math.max(tallest, 1))}))`,
    widths: [share(a), share(b)],
  };
}

function ImageSides({
  versions,
  urls,
  action,
  onKeep,
}: SidesProps & { readonly urls: Pair<string> }) {
  const [sizes, setSizes] = useState<Pair<Size | null>>([null, null]);
  const scale = imageScale(sizes);
  const canvas: CSSProperties | undefined = scale.canvas ? { width: scale.canvas } : undefined;
  return (
    <div className="compare-images">
      {versions.map((version, side) => (
        <section key={version.id} className="compare-side">
          <SideHead version={version} action={action} onKeep={onKeep} />
          <div className="compare-image">
            <div className="compare-canvas" style={canvas}>
              <img
                src={urls[side]}
                alt={displayName(version.name)}
                style={{ width: scale.widths[side] }}
                onLoad={(event) => {
                  const { naturalWidth: width, naturalHeight: height } = event.currentTarget;
                  setSizes((now) =>
                    side === 0 ? [{ width, height }, now[1]] : [now[0], { width, height }],
                  );
                }}
              />
            </div>
          </div>
        </section>
      ))}
    </div>
  );
}
