// Which dialog of the main window is open. One at a time; every view opens the next one through
// `open`, so the window has one place that knows what is on screen.

import type { Folder, FolderId, Warning } from "../backend/types";

export type OpenDialog =
  | { readonly kind: "devices" }
  | { readonly kind: "activity" }
  /** What takes space on the server and here (from the view menu, the storage line, a banner). */
  | { readonly kind: "storage" }
  | { readonly kind: "settings" }
  | { readonly kind: "help" }
  /** "Check for updates" in the main menu, or the hint after a failed install. */
  | { readonly kind: "update" }
  | {
      readonly kind: "restore";
      readonly folderId: string;
      readonly tab: "changes" | "versions" | "trash";
      /** Preselected entry (suspected attack) or a file to filter by. */
      readonly entryId?: string;
      readonly path?: string;
      /** Label of the preselected entry ("Before the changes from ..."). */
      readonly beforeDevice?: string;
    }
  | { readonly kind: "conflicts" }
  | { readonly kind: "names" }
  | {
      readonly kind: "massDelete";
      /** This device's deletes, or another device's that wait here (one dialog, two variants). */
      readonly warning: Extract<Warning, { kind: "massDelete" | "incomingDelete" }>;
      /** Opened by the window itself, so closing it puts the focus on the banner. */
      readonly auto?: boolean;
    }
  | {
      readonly kind: "removedHeads";
      readonly warning: Extract<Warning, { kind: "removedHeads" }>;
      readonly auto?: boolean;
    }
  /** A link the OS handed over to a device that is already set up. */
  | { readonly kind: "linkNotNeeded" }
  | { readonly kind: "stopFolder"; readonly folder: Folder }
  | { readonly kind: "folderNumber"; readonly folder: Folder }
  | { readonly kind: "notSynced"; readonly folder: Folder }
  /** A folder's generated directories, each shown in full and decided on its own. */
  | { readonly kind: "generated"; readonly warning: Extract<Warning, { kind: "generated" }> }
  /** The directories this device excludes from a folder, each with "sync again". */
  | { readonly kind: "excluded"; readonly folder: Folder }
  /** A new folder group, or the name of one (UX 6.3). */
  | { readonly kind: "groupName"; readonly groupId: string | null }
  /** One folder or the marked ones; `name` is the folder the menu was opened on. */
  | {
      readonly kind: "moveToGroup";
      readonly folderIds: readonly FolderId[];
      readonly name: string;
    }
  | { readonly kind: "addFolder" }
  /** `link`: a pairing link the OS handed over, filled in. */
  | { readonly kind: "serverScan"; readonly link?: string }
  | { readonly kind: "serverCompare" }
  | { readonly kind: "reanchor"; readonly folderId: string; readonly folderName: string }
  | { readonly kind: "suspect"; readonly warning: Extract<Warning, { kind: "suspect" }> }
  | {
      readonly kind: "suspicious";
      readonly warning: Extract<Warning, { kind: "suspiciousChanges" }>;
    }
  | { readonly kind: "notMe" }
  /**
   * A new recovery code, from the banner of an account without a valid one, from the one that asks
   * for a new key, or from the reminder of the recovery sheet ("Neu erstellen").
   */
  | { readonly kind: "renewRecovery"; readonly from: "noRecoveryCode" | "renewKey" | "reminder" }
  | { readonly kind: "repair"; readonly link?: string };

export type Open = (dialog: OpenDialog) => void;
