// The banner area (UX 6.3): at most one banner, the most urgent; the others are counted on it
// and can be stepped through. Banners are the only place where problems appear in the window.

import { useEffect, useLayoutEffect, useRef, useState, type RefObject } from "react";

import type { FocusRequest, HeadsRequest } from "../App";
import { formatDate, formatList, formatSince, formatSize } from "../format";
import {
  lockedScopes,
  shownWarnings,
  tone,
  withRecoveryReminder,
  type ShownWarning,
} from "../domain/warnings";
import { useLanguage, useT, type Translate } from "../i18n";
import { errorCode } from "../backend/errors";
import type { Backend, ConflictChoice, Folder, FolderId, UpdateOutcome } from "../backend/types";
import { deleteBody, deleteTitle } from "../problems/MassDeleteDialog";
import { headsBody } from "../problems/RemovedHeadsDialog";
import { suspectTitle } from "../problems/SuspectDialog";
import { suspiciousTitle } from "../problems/SuspiciousDialog";
import { useBackend, useIntents, useNow, useSnapshot } from "../ui/backendContext";
import type { Intents } from "../ui/intents";
import { Feedback } from "../ui/parts";
import { errorText, useLoad } from "../ui/useAsync";
import { useUpdates } from "../update/UpdatesContext";
import type { Open } from "./openDialog";
import { useNotes } from "../notes/NotesContext";
import { useRecoveryReminder } from "./recoveryReminder";

interface BannerButton {
  readonly label: string;
  /** Opens a dialog, or runs a backend call whose result line `done` describes. */
  readonly onClick: () => Promise<string | null> | undefined;
  readonly primary?: boolean;
  /**
   * The call answers the banner, which goes at once (the call hides it through the intents or the
   * reminder) and comes back with the error if the call fails. Every other call keeps its banner
   * and shows its button busy until the answer is there.
   */
  readonly settles?: boolean;
}

interface BannerContent {
  readonly title: string | null;
  readonly body: string;
  readonly buttons: readonly BannerButton[];
}

/**
 * Whether this build can update itself: unknown until `getAbout` answered, "off" without an
 * updater key (then "Update now" is hidden instead of failing).
 */
export type UpdatesState = "unknown" | "on" | "off";

/** Generated directories the banner names in full and answers itself; more open the list. */
export const GENERATED_IN_BANNER = 3;

/** Files in two versions that can be looked at one by one; more are answered only together. */
export const CONFLICTS_TO_VIEW = 10;

/**
 * Gives `choice` for the `shown` conflicts, in as many calls as it takes; returns how many of
 * them are left. Conflicts added meanwhile are not part of the answer: the banner asks about them.
 */
async function settleConflicts(
  backend: Backend,
  choice: ConflictChoice,
  shown: number,
): Promise<number> {
  for (let open = shown; ;) {
    const { settled, left } = await backend.settleConflicts(choice, open);
    open -= settled;
    if (left === 0 || settled === 0 || open <= 0) return Math.min(left, Math.max(open, 0));
  }
}

function content(
  warning: ShownWarning,
  t: Translate,
  backend: Backend,
  open: Open,
  since: (ms: number) => string,
  size: (bytes: number) => string,
  updates: {
    readonly state: UpdatesState;
    readonly turnedOff: () => void;
    /** The shared install (update/UpdatesContext.tsx), so the header shows the download. */
    readonly install: () => Promise<UpdateOutcome | null>;
  },
  list: (items: readonly string[]) => string,
  confirmReminder: () => Promise<void>,
  intents: Intents,
  folderOf: (id: FolderId) => Folder | undefined,
  date: (ms: number) => string,
  /** Hangar's notes folder: its place is computed, never chosen (ADR 0003, section 5). */
  notesFolderId: FolderId | null,
): BannerContent {
  const app = t("app.name");
  /** Runs `call` with the banner hidden until it fails or `took` says it changed nothing. */
  const settle = <T,>(call: () => Promise<T>, took?: (result: T) => boolean) =>
    intents.run({ kind: "warningGone", warningId: warning.id }, call, took);
  const copyReport: BannerButton = {
    label: t("common.copyReport"),
    onClick: async () => {
      await backend.copyErrorReport();
      return t("common.reportCopied");
    },
  };
  /** "Update now", for the banners an update answers; only while this build can update itself. */
  const updateNow: BannerButton = {
    label: t("update.now"),
    primary: true,
    onClick: async () => {
      try {
        const outcome = await updates.install();
        // "No" in the native question installs nothing and says nothing; null: an install from
        // elsewhere runs already, and the header shows it.
        if (outcome === null || outcome.kind === "declined") return null;
        return outcome.kind === "upToDate"
          ? t("update.upToDate")
          : t("update.installed", { version: outcome.version, app });
      } catch (error) {
        // A build without an updater key: no error, the button just goes away.
        if (errorCode(error) !== "updatesOff") throw error;
        updates.turnedOff();
        return null;
      }
    },
  };
  switch (warning.kind) {
    // Files on this disk look encrypted (UX 9.6): taking the server's state back is the primary
    // button, since it loses nothing (the changed files go to the recycle bin), and the shell
    // asks once more natively; "That was me" is in the dialog, behind the steps.
    case "suspiciousChanges":
      return {
        title: suspiciousTitle(warning, t),
        body: t("suspicious.body"),
        buttons: [
          {
            label: t("suspicious.revert"),
            primary: true,
            onClick: async () => {
              const outcome = await backend.resolveSuspicious(warning.id, "revert");
              return outcome.kind === "resolved"
                ? t("suspicious.reverted", { count: outcome.count })
                : null;
            },
          },
          {
            label: t("suspect.what"),
            onClick: () => {
              open({ kind: "suspicious", warning });
            },
          },
        ],
      };
    case "suspect":
      return {
        title: suspectTitle(warning, t),
        body: warning.lapsed
          ? `${t("suspect.body", { days: warning.days })} ${t("suspect.lapsed")}`
          : t("suspect.body", { days: warning.days }),
        buttons: [
          {
            label: t("suspect.what"),
            primary: true,
            onClick: () => {
              open({ kind: "suspect", warning });
            },
          },
          {
            label: t("suspect.me"),
            settles: true,
            onClick: async () => {
              await settle(() => backend.dismissSuspect(warning.id));
              return t("suspect.meDone");
            },
          },
        ],
      };
    case "massDelete":
    case "incomingDelete":
      return {
        title: deleteTitle(warning, t),
        body: deleteBody(warning, t),
        buttons: [
          {
            label: t("deletes.decide"),
            primary: true,
            onClick: () => {
              open({ kind: "massDelete", warning });
            },
          },
        ],
      };
    case "removedHeads":
      return {
        title: t("heads.title"),
        body: headsBody(warning, t),
        buttons: [
          {
            label: t("deletes.decide"),
            primary: true,
            onClick: () => {
              open({ kind: "removedHeads", warning });
            },
          },
        ],
      };
    case "removed":
      return {
        title: null,
        // The server's `deviceRemoved` at sign-in does not say who removed this device.
        body:
          warning.by === "" ? t("removed.bodyUnknown") : t("removed.body", { device: warning.by }),
        buttons: [
          {
            label: t("removed.repair"),
            primary: true,
            onClick: () => {
              open({ kind: "repair" });
            },
          },
          {
            label: t("removed.notMe"),
            onClick: () => {
              open({ kind: "notMe" });
            },
          },
        ],
      };
    // The server says this device was removed, which the device cannot check (security review
    // H2); the shell asks natively before it forgets the account here.
    case "removalReported":
      return {
        title: null,
        body: t("removalReported.body", { app }),
        buttons: [
          {
            label: t("removalReported.confirm"),
            primary: true,
            onClick: async () => {
              await backend.confirmDeviceRemoved();
              return null;
            },
          },
          copyReport,
        ],
      };
    // The server's newest version of a folder is beyond a folder's limits (security review M3):
    // an earlier version replaces it.
    case "treeLimit":
      return {
        title: t("treeLimit.title", { folder: warning.folderName }),
        body: t("treeLimit.body", { app }),
        buttons: [
          {
            label: t("folder.menu.versions"),
            primary: true,
            onClick: () => {
              open({ kind: "restore", folderId: warning.folderId, tab: "versions" });
            },
          },
        ],
      };
    case "refused":
      return {
        title: null,
        body: t("refused.body"),
        buttons: [
          {
            label: t("removed.repair"),
            primary: true,
            onClick: () => {
              open({ kind: "repair" });
            },
          },
          copyReport,
        ],
      };
    case "updateRequired": {
      // The engine asks the server again only once an hour; after an update by hand, or once the
      // operator lowered the minimum app version, this asks at once (ADR 0001, amendment
      // "minimum app version").
      const retry: BannerButton = {
        label: t("common.retry"),
        onClick: async () => {
          await backend.retryConnection();
          return null;
        },
      };
      if (updates.state !== "on") {
        return {
          title: null,
          body:
            updates.state === "off" ? t("update.bodyManual", { app }) : t("update.body", { app }),
          buttons: [retry],
        };
      }
      return {
        title: null,
        body: t("update.body", { app }),
        buttons: [updateNow, retry],
      };
    }
    // Folders another device set up with a newer version (a folder profile this build predates):
    // they wait on this device, every other folder syncs. Only an update helps, so the banner
    // cannot be hidden; without a self-update the text says what to do and no button is shown.
    case "foldersNeedUpdate":
      return {
        title: t("needUpdate.title", { folders: list(warning.folders) }),
        body: t(warning.folders.length === 1 ? "needUpdate.bodyOne" : "needUpdate.bodyMany", {
          app,
        }),
        buttons: updates.state === "on" ? [updateNow] : [],
      };
    // Hangar or Hangar Note held a notes scope's lock for about 10 minutes (ADR 0003, section 7):
    // its changes wait, the rest syncs, and it goes on by itself. Nothing to answer, so no button;
    // project scopes are counted because Drive only knows their hashed directory names.
    case "scopeLocked": {
      const { general, projects } = lockedScopes(warning.scopes);
      const which =
        projects === 0
          ? t("scopeLocked.general")
          : general
            ? t("scopeLocked.generalAndProjects", { count: projects })
            : t("scopeLocked.projects", { count: projects });
      return {
        title: t("scopeLocked.title", { folder: warning.folderName }),
        body: `${which} ${t("scopeLocked.body")}`,
        buttons: [],
      };
    }
    case "serverIdentity": {
      const compare: BannerButton = {
        label: t("server.fix.compare"),
        primary: !warning.hasOtherDevice,
        onClick: () => {
          open({ kind: "serverCompare" });
        },
      };
      return {
        title: null,
        body: t("server.identity", { app }),
        buttons: warning.hasOtherDevice
          ? [
              {
                label: t("server.fix.scan"),
                primary: true,
                onClick: () => {
                  open({ kind: "serverScan" });
                },
              },
              compare,
            ]
          : [compare],
      };
    }
    case "olderState":
      return {
        title: t("older.title", { folder: warning.folderName }),
        body: `${t("older.body")} ${t("older.localOk")}`,
        buttons: [
          {
            label: t("older.resume"),
            primary: true,
            onClick: () => {
              open({
                kind: "reanchor",
                folderId: warning.folderId,
                folderName: warning.folderName,
              });
            },
          },
          {
            label: t("older.check"),
            onClick: async () => {
              const result = await backend.checkOlderState(warning.folderId);
              return result === "stillOlder" ? t("older.stillOlder") : null;
            },
          },
        ],
      };
    case "missingFolder":
      // The notes folder is only ever Hangar's own: it is neither moved nor created again here
      // (ADR 0003, section 5), so the banner explains that instead of offering either.
      if (warning.folderId === notesFolderId) {
        return {
          title: t("missing.title", { folder: warning.folderName }),
          body: `${t("missing.body", { app })} ${t("missing.notes", { app })}`,
          buttons: [],
        };
      }
      return {
        title: t("missing.title", { folder: warning.folderName }),
        body: t("missing.body", { app }),
        buttons: [
          {
            label: t("missing.find"),
            primary: true,
            onClick: async () => {
              const result = await backend.findMissingFolder(warning.folderId);
              if (result.kind !== "refused") return null;
              return result.reason === "wrongFolder"
                ? t("missing.wrongFolder", { folder: warning.folderName })
                : folderRefusalText(result.reason, result.folder, t);
            },
          },
          {
            label: t("missing.redownload"),
            onClick: async () => {
              await backend.redownloadFolder(warning.folderId);
              return null;
            },
          },
        ],
      };
    // No recovery code works for the account (the app ended between a recovery's join and its
    // new code): the person makes one now. The banner cannot be hidden, it goes once the new
    // code is confirmed.
    case "noRecoveryCode":
      return {
        title: t("noRecoveryCode.title"),
        body: t("noRecoveryCode.body"),
        buttons: [
          {
            label: t("noRecoveryCode.create"),
            primary: true,
            onClick: () => {
              open({ kind: "renewRecovery", from: "noRecoveryCode" });
            },
          },
        ],
      };
    // There is a key, but it was never saved or no longer fits the server. Like the one above it
    // cannot be hidden and goes once a new key is confirmed.
    case "renewKey":
      return {
        ...(warning.reason === "notSaved"
          ? { title: t("renewKey.notSaved.title"), body: t("renewKey.notSaved.body") }
          : { title: t("renewKey.serverChanged.title"), body: t("renewKey.serverChanged.body") }),
        buttons: [
          {
            label: t("noRecoveryCode.create"),
            primary: true,
            onClick: () => {
              open({ kind: "renewRecovery", from: "renewKey" });
            },
          },
        ],
      };
    // Only shown before the device has an account (the setup says it there); kept here so a
    // pending recovery never ends up without a word.
    case "recoveryPending":
      return {
        title: t("recoveryPending.title"),
        body: t("recoveryPending.body", { app }),
        buttons: [],
      };
    // Folders whose key could not be read after this device's recovery (follow-up review LOW 2).
    // Calm: they come back by themselves. Only the started-over folder list, where waiting
    // brings nothing back, can be hidden (the engine refuses it while folders are named).
    case "foldersUnreadable": {
      const named = warning.folders.length > 0;
      const parts = [
        named
          ? t(warning.folders.length === 1 ? "unreadable.bodyOne" : "unreadable.bodyMany")
          : null,
        warning.folderList ? t("unreadable.list") : null,
      ].filter((part) => part !== null);
      return {
        title: named
          ? t("unreadable.title", { folders: list(warning.folders) })
          : t("unreadable.listTitle"),
        body: parts.join(" "),
        buttons: named
          ? []
          : [
              {
                label: t("unreadable.dismiss"),
                settles: true,
                onClick: async () => {
                  await settle(() => backend.dismissSuspect(warning.id));
                  return null;
                },
              },
            ],
      };
    }
    case "quotaFull":
      return { title: t("quotaFull.title"), body: t("quotaFull.body"), buttons: [copyReport] };
    case "quota":
      return {
        title: t("quota.title"),
        body: t("quota.body"),
        buttons: [
          {
            label: t("storage.open"),
            onClick: () => {
              open({ kind: "storage" });
            },
          },
        ],
      };
    case "serverDisk":
      return { title: t("serverDisk.title"), body: t("serverDisk.body"), buttons: [copyReport] };
    case "diskFull":
      return {
        title: t("disk.title"),
        body: t("disk.body", { app, size: size(warning.needed) }),
        buttons: [
          {
            label: t("disk.open"),
            primary: true,
            onClick: async () => {
              await backend.openStorageSettings();
              return null;
            },
          },
        ],
      };
    case "serverLong":
      return {
        title: null,
        body: t("offline.serverLong", { since: since(warning.since) }),
        buttons: [
          copyReport,
          {
            label: t("common.retry"),
            onClick: async () => {
              await backend.retryConnection();
              return null;
            },
          },
        ],
      };
    // One question for all of them, however many there are (UX 7.1).
    case "conflicts": {
      const answer = (choice: ConflictChoice, done: string) => async () => {
        const left = await settle(
          () => settleConflicts(backend, choice, warning.count),
          (open) => open === 0,
        );
        return left === 0 ? done : t("conflict.someLeft");
      };
      const view: BannerButton = {
        label: t("conflict.view"),
        onClick: () => {
          open({ kind: "conflicts" });
        },
      };
      return {
        title: t("conflict.banner", { count: warning.count }),
        body: t("conflict.ask", { versions: t("folder.menu.versions") }),
        buttons: [
          {
            label: t("conflict.keepNewest"),
            primary: true,
            settles: true,
            onClick: answer("newest", t("conflict.keptNewest")),
          },
          {
            label: t("conflict.keepBoth"),
            settles: true,
            onClick: answer("both", t("conflict.keptAll")),
          },
          ...(warning.count <= CONFLICTS_TO_VIEW ? [view] : []),
        ],
      };
    }
    // The calm reminder of the recovery sheet (UX 10.3): the answer it expects comes first.
    case "recoveryReminder": {
      const keep: BannerButton = {
        label: t("recoveryReminder.keep"),
        primary: warning.reason === "periodic",
        // Not in the snapshot: the reminder's own state hides it at once (recoveryReminder.ts).
        settles: true,
        onClick: async () => {
          await confirmReminder();
          return t("recoveryReminder.kept");
        },
      };
      const print: BannerButton = {
        label: t("recoveryReminder.print"),
        primary: warning.reason === "oldSheet",
        onClick: () => {
          open({ kind: "renewRecovery", from: "reminder" });
        },
      };
      return warning.reason === "oldSheet"
        ? {
            title: t("recoveryReminder.oldSheet.title"),
            body: t("recoveryReminder.oldSheet.body", { app }),
            buttons: [print, keep],
          }
        : {
            title: t("recoveryReminder.periodic.title"),
            body: t("recoveryReminder.periodic.body"),
            buttons: [keep, print],
          };
    }
    // Generated directories (ADR 0001): a calm question. The banner answers only what it names
    // in full (security review M1): from the fourth finding on it names a few and opens the list
    // where every directory is shown with its kind and its files and decided on its own. Nothing
    // is lost either way, so the answer needs no confirmation.
    case "generated": {
      const count = warning.entries.length;
      const title = t("generated.title", { count, folder: warning.folderName });
      const named = warning.entries.slice(0, GENERATED_IN_BANNER).map((entry) => entry.path);
      if (count > GENERATED_IN_BANNER) {
        return {
          title,
          body: t("generated.bodyMany", { names: list(named) }),
          buttons: [
            {
              label: t("generated.view"),
              primary: true,
              onClick: () => {
                open({ kind: "generated", warning });
              },
            },
          ],
        };
      }
      const ids = warning.entries.map((entry) => entry.id);
      // A full list of exclusions answers nothing: the banner comes back and says so. An answer
      // that took none of the directories (the engine knows them no longer, a newer warning is on
      // its way) brings the banner back without a word, never "0 excluded".
      const answer = async (exclude: boolean) => {
        const outcome = await settle(
          () => backend.answerGenerated(warning.folderId, ids, exclude),
          (result) => result.kind === "done" && result.count > 0,
        );
        if (outcome.kind === "full") return t("generated.full");
        const answered = outcome.count;
        if (answered === 0) return null;
        return exclude
          ? t("generated.excluded", { count: answered })
          : t("generated.kept", { count: answered });
      };
      return {
        title,
        body: t("generated.body", { names: list(named) }),
        buttons: [
          {
            label: t("generated.exclude"),
            primary: true,
            settles: true,
            onClick: () => answer(true),
          },
          { label: t("generated.keep"), settles: true, onClick: () => answer(false) },
        ],
      };
    }
    // Generated directories excluded without a question (the default setting): a calm notice
    // that names them once. "Got it" only acknowledges, the exclusions stay. One directory is synced
    // again from here (the shell asks natively when copies would stay); several open the list
    // of exclusions, where each is decided on its own.
    case "generatedExcluded": {
      const count = warning.entries.length;
      const named = warning.entries.slice(0, GENERATED_IN_BANNER).map((entry) => entry.path);
      const folder = folderOf(warning.folderId);
      const [only] = warning.entries;
      const again: BannerButton | null =
        count === 1 && only !== undefined
          ? {
              label: t("excluded.include"),
              onClick: async () => {
                const copies = await backend.includeExcluded(warning.folderId, only.id);
                return copies > 0
                  ? t("excluded.includedCopies", { path: only.path, count: copies })
                  : t("excluded.included", { path: only.path });
              },
            }
          : folder === undefined
            ? null
            : {
                label: t("generated.view"),
                onClick: () => {
                  open({ kind: "excluded", folder });
                },
              };
      return {
        title: t("generatedExcluded.title", { count, folder: warning.folderName }),
        body:
          count > GENERATED_IN_BANNER
            ? t("generatedExcluded.bodyMany", { names: list(named) })
            : t("generatedExcluded.body", { names: list(named) }),
        buttons: [
          {
            label: t("generatedExcluded.ok"),
            primary: true,
            settles: true,
            onClick: async () => {
              await settle(() => backend.dismissSuspect(warning.id));
              return null;
            },
          },
          ...(again === null ? [] : [again]),
        ],
      };
    }
    // The folder's ignore list changed (security review M1): never silent, since the file comes
    // from every device of the account. It says what changed for this device and where it was
    // changed; "Got it" only acknowledges.
    case "ignoreChanged": {
      // A change of another device that takes no file here now still decides about the files
      // to come, so it is named too (review R1).
      const none = warning.ignored === 0 && warning.freed === 0;
      const parts = [
        warning.ignored > 0 ? t("ignoreChanged.ignored", { count: warning.ignored }) : null,
        warning.freed > 0 ? t("ignoreChanged.freed", { count: warning.freed }) : null,
        none ? t("ignoreChanged.rules") : null,
        warning.device === null ? null : t("ignoreChanged.device", { device: warning.device }),
      ].filter((part): part is string => part !== null);
      return {
        // The global list of the settings has its own title, and its button opens that list, not
        // the folder's own one (the hint after it is the settings row's).
        title: warning.global
          ? t("ignoreChanged.globalTitle", { folder: warning.folderName })
          : t("ignoreChanged.title", { folder: warning.folderName }),
        body: parts.join(" "),
        buttons: [
          {
            label: t("ignoreChanged.ok"),
            primary: true,
            settles: true,
            onClick: async () => {
              await settle(() => backend.dismissSuspect(warning.id));
              return null;
            },
          },
          {
            label: t("ignoreChanged.open"),
            onClick: async () => {
              if (warning.global) {
                await backend.editGlobalIgnoreFile();
                return t("settings.ignoreListHint");
              }
              await backend.editIgnoreFile(warning.folderId);
              return t("ignoreFile.hint");
            },
          },
        ],
      };
    }
    // A change of the ignore list another device made waits here (security review M1): the
    // previous list applies until the person decides. Keeping it is the primary button, since it
    // loses nothing; "Apply" asks once more natively with the number the backend counted.
    case "ignoreHeld": {
      const device =
        warning.device === null
          ? null
          : warning.deviceAdded === null
            ? t("ignoreChanged.device", { device: warning.device })
            : `${t("ignoreChanged.device", { device: warning.device })} ${t(
                "incoming.deviceSince",
                { device: warning.device, date: date(warning.deviceAdded) },
              )}`;
      const what = warning.everything
        ? t("ignoreHeld.everything")
        : t("ignoreHeld.body", { count: warning.count });
      return {
        title: t("ignoreHeld.title", { folder: warning.folderName }),
        body: device === null ? what : `${what} ${device}`,
        buttons: [
          {
            label: t("ignoreHeld.keep"),
            primary: true,
            settles: true,
            onClick: async () => {
              const answer = await settle(
                () => backend.resolveIgnoreChange(warning.id, false),
                (result) => result.kind === "kept",
              );
              return answer.kind === "kept" ? t("ignoreHeld.kept") : null;
            },
          },
          {
            label: t("ignoreHeld.accept"),
            settles: true,
            onClick: async () => {
              const answer = await settle(
                () => backend.resolveIgnoreChange(warning.id, true),
                (result) => result.kind === "accepted",
              );
              return answer.kind === "accepted" ? t("ignoreHeld.accepted") : null;
            },
          },
          {
            label: t("ignoreChanged.open"),
            onClick: async () => {
              await backend.editIgnoreFile(warning.folderId);
              return t("ignoreFile.hint");
            },
          },
        ],
      };
    }
    case "names":
      return {
        title: t("names.banner", { count: warning.count }),
        body: t("names.ignoreHelp"),
        buttons: [
          {
            label: t("conflict.view"),
            onClick: () => {
              open({ kind: "names" });
            },
          },
        ],
      };
  }
}

export function folderRefusalText(
  reason: "network" | "root" | "system" | "nested" | "noAccess" | "wrongFolder",
  folder: string | null,
  t: Translate,
): string {
  const app = t("app.name");
  switch (reason) {
    case "network":
      return t("error.folder.network");
    case "root":
      return t("error.folder.root");
    case "system":
      return t("error.folder.system");
    case "nested":
      return t("error.folder.nested", { folder: folder ?? "" });
    case "noAccess":
      return t("error.folder.noAccess", { app });
    case "wrongFolder":
      return t("missing.wrongFolder", { folder: folder ?? "" });
  }
}

/**
 * Where the focus goes when the banner that had it went away (UX 12): to the next banner, else to
 * the line below that says how the answer went, else to the status heading that opens the content.
 * `region` is the banner area's element: the banner shown, or the slot that holds only the lines.
 */
export function focusBannerArea(region: HTMLElement | null, heading: HTMLElement | null): void {
  const hasContent =
    region !== null && (region.classList.contains("banner") || region.childElementCount > 0);
  (hasContent ? region : heading)?.focus();
}

function focusIsLost(): boolean {
  const active = document.activeElement;
  return active === null || active === document.body;
}

export function BannerArea({
  open,
  focus,
  heads,
  region,
  heading,
  dialogOpen,
}: {
  readonly open: Open;
  readonly focus: FocusRequest;
  /** The last `removedHeads` event: its question comes to the front once the warning is there. */
  readonly heads: HeadsRequest | null;
  /** The banner element, so the window can put the focus back on it. */
  readonly region: RefObject<HTMLDivElement | null>;
  /** The status heading, where the focus goes when no banner and no line is left. */
  readonly heading: RefObject<HTMLHeadingElement | null>;
  /** Whether a dialog of the window is open; the reminder is asked again once it closes. */
  readonly dialogOpen: boolean;
}) {
  const t = useT();
  const language = useLanguage();
  const backend = useBackend();
  const intents = useIntents();
  const snapshot = useSnapshot();
  const notesFolderId = useNotes()?.view?.notesFolderId ?? null;
  const now = useNow();
  const recoveryReminder = useRecoveryReminder(dialogOpen);
  const warnings = withRecoveryReminder(shownWarnings(snapshot, now), recoveryReminder.reminder);
  const [currentId, setCurrentId] = useState<string | null>(null);
  const [feedback, setFeedback] = useState<{ id: string; text: string } | null>(null);
  const [failure, setFailure] = useState<{ id: string; error: unknown } | null>(null);
  // The buttons whose call runs (`banner id:label`): each is busy on its own, the rest of the
  // window stays usable, and a call never runs twice at once.
  const running = useRef(new Set<string>());
  const [busy, setBusy] = useState<ReadonlySet<string>>(() => new Set());
  const [refocus, setRefocus] = useState(0);
  const autoOpened = useRef(new Set<string>());
  const handledHeads = useRef(0);
  // Only a needed update asks whether this build can update itself.
  const needsUpdate = warnings.some(
    (item) => item.kind === "updateRequired" || item.kind === "foldersNeedUpdate",
  );
  const [about] = useLoad(
    () => (needsUpdate ? backend.getAbout() : Promise.resolve(null)),
    [backend, needsUpdate],
  );
  const [refusedUpdate, setRefusedUpdate] = useState(false);
  const shared = useUpdates();
  const updates: UpdatesState = refusedUpdate
    ? "off"
    : about.status === "loading"
      ? "unknown"
      : about.status === "ready" && about.data?.updates === false
        ? "off"
        : "on";

  const index = Math.max(
    0,
    warnings.findIndex((warning) => warning.id === currentId),
  );
  const warning = warnings[index];

  // A notification click or "Show problem" in the tray brings its banner forward and focuses it.
  const [handledFocus, setHandledFocus] = useState(0);
  if (focus.at !== handledFocus) {
    setHandledFocus(focus.at);
    if (focus.warningId) setCurrentId(focus.warningId);
    else setCurrentId(null);
  }
  useEffect(() => {
    if (focus.at > 0) focusBannerArea(region.current, heading.current);
  }, [focus.at, region, heading]);

  // Whether the window's focus was last in the banner area. A dialog lies over the window and
  // leaves this as it was: what counts once it closes is where the person was before it opened.
  const focusWasHere = useRef(false);

  // An answered banner goes at once and one whose answer failed comes back; the line saying how
  // the answer went comes later. The focus follows each step (`focusBannerArea`) instead of
  // falling out of the window, unless the person has moved it elsewhere meanwhile (a dialog, the
  // folder list, a button of the next banner, a click on a spot that focuses nothing).
  useLayoutEffect(() => {
    if (refocus === 0) return;
    if ((focusIsLost() && focusWasHere.current) || document.activeElement === heading.current) {
      focusBannerArea(region.current, heading.current);
    }
  }, [refocus, region, heading]);
  useEffect(() => {
    const onFocusIn = (event: FocusEvent) => {
      const target = event.target;
      if (!(target instanceof Element) || target.closest(".overlay") !== null) return;
      focusWasHere.current = region.current?.contains(target) ?? false;
    };
    // A click beside the banner area moves the person's attention, even where it focuses nothing.
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target;
      if (!(target instanceof Element) || target.closest(".overlay") !== null) return;
      if (!(region.current?.contains(target) ?? false)) focusWasHere.current = false;
    };
    // A press of a banner button counts even where it does not focus the button (a click in
    // WebKit on macOS focuses no button).
    const onClick = (event: MouseEvent) => {
      const target = event.target;
      if (target instanceof Element && (region.current?.contains(target) ?? false)) {
        focusWasHere.current = true;
      }
    };
    document.addEventListener("focusin", onFocusIn);
    document.addEventListener("pointerdown", onPointerDown);
    document.addEventListener("click", onClick, true);
    return () => {
      document.removeEventListener("focusin", onFocusIn);
      document.removeEventListener("pointerdown", onPointerDown);
      document.removeEventListener("click", onClick, true);
    };
  }, [region]);

  // A banner that goes by itself (the snapshot no longer has it after a call that keeps it busy, a
  // dialog that decided it, a new recovery code, the button to the next banner) takes its focused
  // button with it: the focus moves on as after an answer. Never under an open dialog, never when
  // the person was elsewhere.
  const shownId = warning?.id ?? null;
  useLayoutEffect(() => {
    if (dialogOpen || !focusWasHere.current || !focusIsLost()) return;
    focusBannerArea(region.current, heading.current);
  }, [shownId, dialogOpen, region, heading]);

  // Many deletions and changes of a removed device need a decision, so they also open their
  // dialog once (UX 8.1, 8.9); a new `removedHeads` event opens its question again.
  useEffect(() => {
    if (heads && heads.at !== handledHeads.current) {
      const item = warnings.find(
        (warning) => warning.kind === "removedHeads" && warning.folderId === heads.folderId,
      );
      if (item?.kind === "removedHeads") {
        handledHeads.current = heads.at;
        autoOpened.current.add(item.id);
        open({ kind: "removedHeads", warning: item, auto: true });
        return;
      }
    }
    for (const item of warnings) {
      if (autoOpened.current.has(item.id)) continue;
      if (item.kind === "massDelete" || item.kind === "incomingDelete") {
        autoOpened.current.add(item.id);
        open({ kind: "massDelete", warning: item, auto: true });
        break;
      }
      if (item.kind === "removedHeads") {
        autoOpened.current.add(item.id);
        open({ kind: "removedHeads", warning: item, auto: true });
        break;
      }
    }
  }, [warnings, open, heads]);

  /** A line of banner `id`: on its banner, or on the one shown once it has gone. */
  const belongs = (id: string) =>
    warning === undefined || id === warning.id || !warnings.some((item) => item.id === id);
  const lines = (
    <>
      {feedback && belongs(feedback.id) && <Feedback>{feedback.text}</Feedback>}
      {failure && belongs(failure.id) && (
        <Feedback tone="error">{errorText(failure.error, t)}</Feedback>
      )}
    </>
  );

  if (!warning) {
    // Stays as the banner area even without a line, so the focus of an answered last banner has
    // a place to go; without a line it takes no room.
    return (
      <div
        ref={region}
        className={feedback || failure ? "banner-slot banner-after" : "banner-slot"}
        tabIndex={-1}
      >
        {lines}
      </div>
    );
  }

  const press = (button: BannerButton) => {
    const id = warning.id;
    const key = `${id}:${button.label}`;
    if (running.current.has(key)) return;
    running.current.add(key);
    setFeedback(null);
    setFailure(null);
    // Inside the guard: the backend call starts here, once per press.
    const result = button.onClick();
    if (!(result instanceof Promise)) {
      running.current.delete(key);
      return;
    }
    if (button.settles) setRefocus((n) => n + 1);
    else setBusy((keys) => new Set(keys).add(key));
    void result
      .then(
        (text) => {
          setFeedback(text ? { id, text } : null);
        },
        (error: unknown) => {
          setFailure({ id, error });
          // A banner that came back stands in front, with its error.
          if (button.settles) setCurrentId(id);
        },
      )
      .finally(() => {
        running.current.delete(key);
        setBusy((keys) => {
          const left = new Set(keys);
          left.delete(key);
          return left;
        });
        // Also after a call that kept its banner: the banner may have gone meanwhile, and the
        // line with the answer is where the focus belongs then.
        setRefocus((n) => n + 1);
      });
  };

  const view = content(
    warning,
    t,
    backend,
    open,
    (ms) => formatSince(language, ms, now),
    (bytes) => formatSize(language, bytes),
    {
      state: updates,
      turnedOff: () => {
        setRefusedUpdate(true);
      },
      install: shared.install,
    },
    (items) => formatList(language, items),
    recoveryReminder.confirm,
    intents,
    (id) => snapshot.folders.find((folder) => folder.id === id),
    (ms) => formatDate(language, ms, now),
    notesFolderId,
  );
  const others = warnings.length - 1;
  const kind = tone(warning);
  const titleId = `banner-${warning.id}`;
  const next = warnings[(index + 1) % warnings.length];

  return (
    <div
      ref={region}
      key={warning.id}
      className={`banner banner-${kind}`}
      role={kind === "info" ? "status" : "alert"}
      aria-labelledby={view.title ? titleId : undefined}
      tabIndex={-1}
    >
      <div className="banner-text">
        {view.title && (
          <h2 id={titleId} className="banner-title">
            {view.title}
          </h2>
        )}
        <p className="banner-body">{view.body}</p>
        {lines}
      </div>
      {(view.buttons.length > 0 || others > 0) && (
        <div className="banner-actions">
          {view.buttons.map((button) => {
            const pending = busy.has(`${warning.id}:${button.label}`);
            return (
              <button
                key={button.label}
                type="button"
                className={button.primary ? "button primary small" : "button secondary small"}
                aria-disabled={pending || undefined}
                aria-busy={pending || undefined}
                onClick={(event) => {
                  // The second click of a double click lands on whatever took the place of the
                  // first one's button (the next banner, once an answer hid this one): only
                  // single clicks and the keyboard press a banner's button.
                  if (event.detail > 1) return;
                  press(button);
                }}
              >
                {button.label}
              </button>
            );
          })}
          {others > 0 && next && (
            <button
              type="button"
              className="link-button banner-more"
              onClick={() => {
                setFeedback(null);
                setFailure(null);
                setCurrentId(next.id);
              }}
            >
              {t("main.moreNotices", { count: others })}
            </button>
          )}
        </div>
      )}
    </div>
  );
}
