// Example data for the mock backend: two folders, three devices, a week of history. Times are
// relative to `now`, so the window always shows "2 min ago" and "yesterday" the same way.

import type {
  ActivityEntry,
  ChangeEntry,
  ConflictComparison,
  ConflictGroup,
  Device,
  Folder,
  Millis,
  NameIssue,
  GeneratedEntry,
  LargeFile,
  NotSyncedEntry,
  NumberRows,
  QrMatrix,
  TimelineEntry,
  TrashItem,
  TreeNode,
} from "../types";

export const MINUTE = 60_000;
export const HOUR = 60 * MINUTE;
export const DAY = 24 * HOUR;

export const HOST = "drive.example.org";
export const HOME = "C:\\Users\\Alex";

export const THIS_DEVICE = "Arbeitslaptop";
export const OTHER_DEVICE = "Büro-PC";
/** A device this account removed; its changes stop a folder in the "removedHeads" scenario. */
export const REMOVED_DEVICE = "Alter Laptop";

/** IDs of the example account, lowercase hex as the backend sends them. */
export const ACCOUNT = "3f9a12c08b7e44d1a0b2c3d4e5f60718";
export const SERVER_ID = "9c41d07e2ab35f68c1e0d4b7a3925f16";
export const GENESIS = "e7b2049c55a1d3f8b6c0e91a24d7f35c8b19a6e0d2c4f7a3b5e8d1c6f0a9b2e4";
/** The account behind the pairing link "...#stranger": an account the person does not know. */
export const STRANGER_ACCOUNT = "c0ffee00d15ea5e0ba5eba11deadbeef";

/** Devices of that unknown account, as this device sees them right after joining. */
export function strangerDevices(now: Millis): Device[] {
  return [
    { id: "d-this", name: THIS_DEVICE, kind: "laptop", isThis: true, lastSeen: now, added: now },
    {
      id: "d-x1",
      name: "DESKTOP-7Q2KF0M",
      kind: "desktop",
      isThis: false,
      lastSeen: now - 2 * HOUR,
      added: now - 3 * DAY,
    },
  ];
}

export function folders(): Folder[] {
  return [
    {
      id: "f-main",
      name: "Hangar Drive",
      path: `${HOME}\\Hangar Drive`,
      status: { kind: "upToDate" },
      phase: { kind: "idle" },
      freezeDays: null,
      notSyncedCount: 0,
      heldCount: 0,
      bytes: 2_412_000_000,
      fileCount: 1_234,
      excludedCount: 0,
      oldGitBytes: 0,
    },
    {
      id: "f-photos",
      name: "Fotos",
      path: "D:\\Fotos",
      status: { kind: "upToDate" },
      phase: { kind: "idle" },
      freezeDays: null,
      notSyncedCount: 0,
      heldCount: 0,
      bytes: 86_300_000_000,
      fileCount: 18_406,
      excludedCount: 0,
      oldGitBytes: 0,
    },
  ];
}

/** The music folder of the scenarios that sync it, with the given status. */
export function musicFolder(status: Folder["status"]): Folder {
  return {
    id: "f-music",
    name: "Musik",
    path: "D:\\Musik",
    status,
    phase: { kind: "idle" },
    freezeDays: null,
    notSyncedCount: 0,
    heldCount: 0,
    bytes: 18_300_000_000,
    fileCount: 4_210,
    excludedCount: 0,
    oldGitBytes: 0,
  };
}

/**
 * Hangar Note's notes folder, with two notes beyond its limits, and a second notes folder another
 * device set up, which stays stopped (ADR 0003, section 6).
 */
export function notesFolders(): Folder[] {
  const notes: Folder = {
    id: NOTES_FOLDER_ID,
    name: "Notizen",
    path: `${HOME}\\Notizen`,
    status: { kind: "upToDate" },
    phase: { kind: "idle" },
    freezeDays: null,
    notSyncedCount: notesNotSynced().length,
    heldCount: 0,
    bytes: 3_400_000,
    fileCount: 212,
    excludedCount: 0,
    oldGitBytes: 0,
  };
  return [
    notes,
    {
      ...notes,
      id: "f-notes-2",
      path: "D:\\Notizen",
      status: { kind: "stopped", reason: "secondNotesFolder" },
      notSyncedCount: 0,
      bytes: 1_100_000,
      fileCount: 48,
    },
  ];
}

/**
 * The largest files of the example folders, as the engine walks their current trees: one long
 * name and one deep path, so the list can be judged at 320 px.
 */
export function largestFiles(): LargeFile[] {
  const photo = (path: string, size: number): LargeFile => ({
    folderId: "f-photos",
    folderName: "Fotos",
    path,
    name: path.split("/").pop() ?? path,
    size,
  });
  const main = (path: string, size: number): LargeFile => ({
    folderId: "f-main",
    folderName: "Hangar Drive",
    path,
    name: path.split("/").pop() ?? path,
    size,
  });
  return [
    photo("Videos/Hochzeit Anna und Ben, ganzer Tag in voller Länge.mp4", 14_800_000_000),
    photo("Videos/Urlaub 2026 Drohne.mov", 6_300_000_000),
    photo("Sicherung/Handy 2025-12.zip", 4_100_000_000),
    main("Projekte/Kundenprojekt Nordwind/Abgabe/Rohschnitt final v3.mp4", 1_250_000_000),
    photo("Videos/Geburtstag Mia.mp4", 980_000_000),
    main("Werkzeuge/Installer/hangar-drive-setup.exe", 412_000_000),
    photo("Urlaub/Panorama Dolomiten.tif", 388_000_000),
    main("Projekte/Bericht Anhang.pdf", 96_000_000),
    photo("Urlaub/Urlaub 014.jpg", 18_400_000),
    main("Projekte/Bericht.docx", 2_100_000),
  ];
}

export function activity(now: Millis): ActivityEntry[] {
  return [
    {
      kind: "file",
      id: "a1",
      folderId: "f-main",
      folderName: "Hangar Drive",
      name: "Bericht.docx",
      path: "Projekte/Bericht.docx",
      action: "changed",
      device: null,
      at: now - 2 * MINUTE,
    },
    {
      kind: "file",
      id: "a2",
      folderId: "f-photos",
      folderName: "Fotos",
      name: "Urlaub 014.jpg",
      path: "Urlaub/Urlaub 014.jpg",
      action: "fromDevice",
      device: OTHER_DEVICE,
      at: now - 62 * MINUTE,
    },
    {
      kind: "group",
      id: "a3",
      folderId: "f-photos",
      folderName: "Fotos",
      count: 120,
      at: now - 3 * HOUR,
    },
    {
      kind: "file",
      id: "a4",
      folderId: "f-main",
      folderName: "Hangar Drive",
      name: "Angebot Müller.pdf",
      path: "Kunden/Angebot Müller.pdf",
      action: "restored",
      device: null,
      at: now - 5 * HOUR,
    },
    {
      kind: "file",
      id: "a5",
      folderId: "f-main",
      folderName: "Hangar Drive",
      name: "Notizen.txt",
      path: "Notizen.txt",
      action: "deleted",
      device: null,
      at: now - DAY - 2 * HOUR,
    },
    {
      kind: "remoteDeleted",
      id: "a6",
      folderId: "f-photos",
      folderName: "Fotos",
      count: 14,
      device: OTHER_DEVICE,
      at: now - DAY - 4 * HOUR,
    },
    {
      kind: "file",
      id: "a7",
      folderId: "f-main",
      folderName: "Hangar Drive",
      name: "Plan 2027.xlsx",
      path: "Projekte/Plan 2027.xlsx",
      action: "renamed",
      device: null,
      at: now - 3 * DAY,
    },
  ];
}

export function devices(now: Millis): Device[] {
  return [
    {
      id: "d-this",
      name: THIS_DEVICE,
      kind: "laptop",
      isThis: true,
      lastSeen: now,
      added: now - 30 * DAY,
    },
    {
      id: "d-office",
      name: OTHER_DEVICE,
      kind: "desktop",
      isThis: false,
      lastSeen: now - 5 * MINUTE,
      added: now - 54 * DAY,
    },
    {
      id: "d-old",
      name: REMOVED_DEVICE,
      kind: "laptop",
      isThis: false,
      lastSeen: now - 104 * DAY,
      added: now - 400 * DAY,
    },
  ];
}

export function conflicts(now: Millis): ConflictGroup[] {
  return [
    {
      id: "c1",
      folderId: "f-main",
      folderName: "Hangar Drive",
      path: "Projekte",
      kind: "content",
      versions: [
        {
          id: "c1-a",
          name: "Bericht.docx",
          device: OTHER_DEVICE,
          modified: now - 40 * MINUTE,
          size: 48_200,
          original: true,
        },
        {
          id: "c1-b",
          name: `Bericht (Konflikt ${THIS_DEVICE} 2026-11-26).docx`,
          device: THIS_DEVICE,
          modified: now - 35 * MINUTE,
          size: 51_900,
          original: false,
        },
      ],
      compare: null,
    },
    {
      id: "c2",
      folderId: "f-photos",
      folderName: "Fotos",
      path: "Urlaub",
      kind: "caseOnly",
      compare: "image",
      versions: [
        {
          id: "c2-a",
          name: "Strand.JPG",
          device: OTHER_DEVICE,
          modified: now - 2 * DAY,
          size: 3_400_000,
          original: true,
        },
        {
          id: "c2-b",
          name: "strand.jpg",
          device: THIS_DEVICE,
          modified: now - 2 * DAY + 20 * MINUTE,
          size: 3_350_000,
          original: false,
        },
      ],
    },
  ];
}

const TRIP = `Reiseplan Lissabon
==================

Freitag
- 07:40 Flug ab Frankfurt
- Hotel am Rossio, Check-in ab 14 Uhr
- Abends: Fado in der Alfama

Samstag
- Tram 28 früh nehmen
- Mittag im Time Out Market
- Sonnenuntergang am Miradouro da Graça

Sonntag
- Belém: Kloster und Pastéis
- 18:15 Rückflug
`;

const TRIP_CHANGED = `Reiseplan Lissabon
==================

Freitag
- 07:40 Flug ab Frankfurt
- Hotel am Rossio, Check-in ab 15 Uhr
- Abends: Fado in der Alfama

Samstag
- Tram 28 früh nehmen
- Sonnenuntergang am Miradouro da Graça
- Abendessen im Bairro Alto, Tisch für vier um 20 Uhr reserviert, Bestätigung kam per Mail

Sonntag
- Belém: Kloster und Pastéis
- LX Factory, falls Zeit bleibt
- 18:15 Rückflug
`;

const MINUTES = `# Protokoll Elternabend

- Ausflug am 12. Juni
- Kosten: 18 € pro Kind
`;

const MINUTES_A = `# Protokoll Elternabend

- Ausflug am 12. Juni
- Kosten: 20 € pro Kind
- Rückmeldung bis Freitag
`;

const MINUTES_B = `# Protokoll Elternabend

- Ausflug am 19. Juni
- Kosten: 18 € pro Kind
`;

/** Two beaches with the sun in another place: PNG, 360 x 240 and 360 x 225 pixels. */
const BEACH =
  "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAWgAAADwCAIAAACixWkYAAAEyklEQVR42u3UV5IWVBCG4V6OK3MNIIhizlkUQRRBFMzKMMQhDAw5I4igwABXvQi1am64pAnnp3+fqmcBp79T9cay7QlQEiYAyuFYvj0BSmL5TAKUxDMzCVASK2YSoCRW7EiAkli5IwFKYuVsApTEs7MJUBKrZhOgJFbtTICSeG5nApQIB1APx/O7EqAkVu9KgJJYvTsBSuKF3QlQIhxAPRwv7kmAknhpTwKUCAdQD8fLexOgRDiAejhe2ZcAJfHqvgQoEQ6gHo7X5hKgRDiAejhen0uAknhjfwKUCAdQD8ebBxKgJN46kAAlwgHUw/H2wQQoEQ6gHo53DiVASbx7KAFKhAOoh+O9+Zxu/1x+eupvhMFi+jJxP3w8PFQ43p/P6XCfybjX1NwOg8UHh7O7B0jGvaZgARgs/s/JkA94wHB8eCSbeoTVWNJ3ChgsVEM7oByOj45kO4+pGks6DgKDxccL2ctjrcaSdpvAYMIhHFAPx5qFbGRANZb0mgUGizVHs5Fx4Wg1CwwWnxzNLoZVY0mjZWCw+PRYdjE4HI2WgcFCNbQDyuFYeyxbmEg4uowDg8Xa49nCZMLRZBwYLD47ni1MJBxdxoHBYt3xbGEi4egyDgwW605kC5MJR5NxYLBYfyKffBOpxpIW+8Bgsf5ktjCZajQZBwaLz09mCxMJR5dxYLDYcDJbmEg4uowDg8WGU9nCZMLRZBwYLL44lS1MJBxdxoHB4svT2cJEwtFlHBgsGr1VNeBJCcfG09nF4HA0WgYGi41nspFx1Wg1CwwWX53JRoaFo9csMFhsOpO9DKhGu01gsNh0NnsZEY5um8BgsflstvNYq9FxEBgsNp/Ljh5XNXquAYPF1+eyqUdejb5TwGCx5Vz29Qir0XoHGCy2nM/uHjYZ/ReAweKb8zkdHiAZU3M7DBZTdo9kwIhwfHshp9t/mZj6G2Gw2HohAUpi68UEKIltFxOgRDiAeji+u5QAJfH9pQQoEQ6gHo4ffk+AEuEA6uH48XIClMRPlxOgRDiAejh+vpIAJcIB1MPxy5UEKIlf/0iAEuEA6uH47WoClMT2qwlQIhxAPRwzfyZAiXAA9XDsuJYAJTF7LQFKhAOoh2Pn9QQoEQ6gHo5d1xOgJHb/lQAlwgHUw7Hn7wQoEQ6gHo69fydASey7kQAlwgHUwzF3IwFKYu5mApTE/psJUBIHbiVAiXAA9XAcvJUAJXFwMQFK4tBiApTE/GIClMT87QQoicO3E6AkDt9JgJI4cicBSmLhTgKUxMLdBCiJo3cToCSeWrYNoEQ4AOEAhAMQDkA4AOEAEA5AOADhAIQDEA4A4QCEAxAOQDgA4QAQDkA4AOEAhAMQDkA4rAAIByAcgHAAwgEIB4BwAMIBCAcgHIBwAAgHIByAcADCAQgHgHAAwgGMC8fisTUAJcIBCAcgHIBwAMIBCAeAcADCAQgHIByAcAAIByAcgHAAwgEIB4BwAMIBCAcgHIBwAMJhBUA4AOEAhAMQDkA4AIQDEA5AOADhAIQDQDgA4QCEAxAOQDgAhAMQDkA4AOEAhAMQDgDhAIQDEA5AOADhABAOQDgA4QCEAxAOAOEAhAMQDkA4AOEAEA5AOADhAIQDEA5AOACEAxAOQDiAxv4F7hFmWa7BDW4AAAAASUVORK5CYII=";
const BEACH_CHANGED =
  "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAWgAAADhCAIAAABqT7gmAAAEaklEQVR42u3UaW6WZRSA4bMcV+YawBlRnBAnRBFnKyqOSFs6UTrQCRQKYikylPHXWYSa1DRoTOih7fcl73Ml1wruH3fsGkyAkpAAKI9j92AClMTuoQQoiSeGEqAknhxOgBLjAOrjeGo4AUri6ZMJUGIcQH0cz4wkQEk8O5IAJcYB1Mfx3GgClMSe0QQoiT1jCVASz48lQEnsHUuAktg7ngAl8cJ4ApTEixMJUGIcQH0c+yYSoCT2nUqAknjpVAKUxMuTCVBiHEB9HK9MJkBJvHo6AUqMA6iP47WpBCiJ/VMJUBL7pxOgJF6fToCSODCdACVxYCYBSuKNmQQoiTdnE6DEOID6ON6aTYCSePtMApQYB1AfxztzCVBiHEB9HAfnEqAk3p1PgBLjAOrjOLSQACXx3kIClBgHUB/H+4sJUBKHFxOgJA4vJUBJfLCUACVxZCkBSuLI2QQoiQ/PJkBJfHQuAUqMA6iP4+NzCVASn/ySACXGAdTH8emvCVBiHEB9HJ+dT4CS+Px8Ag/158rjImwwDvj/TWxGu+P44kICGza5jAc1WCkGLiQw8EjLeFBTrWJgOaFxW1zGv/bRRrH4cjmhZdt4jXUtRIujywnN2vZrrOt8tzh6MaFNO3SNf97R6XTx1cWEBu3oNdZ1uF58fSmhQT0YR4frGQeu4R31cXxzKaE1PRtHVwPGsd8SmtKza6zrZEPjwDiMoz6Oby8ntKPH11jXvYzx3eWEdvRlHN3LaBwYh3HUx/H97wnt6Ms4upfRODAO46iP44eVhHb0ZRzdyxg/riQ0oi/XWNexksaBd7hGfRw/XUloR1/G0b2McfxKQjv6Mo7uZYzjqwnt6M84Opcxfl5NaEdfxtG9jHFiNaEdfRlH9zLGiasJTen1NbrYMAavJjSlx+PoZMMY+iOhNT27RlcDGgfGYRz1cQxfS2hQD67R4Xpx8lpCg3owjg7XMw68wzXq4xi5ntCsHbpG57vF6PWElm37NVqIFqM3Ehq3nddoo1iM3UhgbMv7aKqVccBW99FgpRi/mcB/bHIZzfaJiZsJPNTfmxBhQ0ysJUBJnFpLgJKYXEuAkpi8lQAlcfpWApTE1O0EKDEOoD6O6dsJUBIzdxKgxDiA+jhm7yZASZy5mwAlxgHUxzF3LwFKYv5eApTE/P0EKImF+wlQEo/tOgZQYhyAcQDGARgHYByAcQAYB2AcgHEAxgEYB4BxAMYBGAdgHIBxABgHYByAcQDGARgHYBwqAMYBGAdgHIBxAMYBYByAcQDGARgHYBwAxgEYB2AcgHEAxgFgHMAjj+PO4iGAEuMAjAMwDsA4AOMAjAPAOADjAIwDMA7AOACMAzAOwDgA4wCMA8A4AOMAjAMwDsA4AONQATAOwDgA4wCMAzAOAOMAjAMwDsA4AOMAMA7AOADjAIwDMA4A4wCMAzAOwDgA4wCMA8A4AOMAjAMwDsA4AIwDMA7AOADjAIwDwDgA4wCMAzAOwDgAjAMwDsA4AOMAuuIvm7iKxA917nEAAAAASUVORK5CYII=";

/** A list saved once with Windows line ends and once with a byte order mark and Unix ones. */
const SHOPPING = "Milch\r\nBrot\r\nÄpfel\r\n";
const SHOPPING_UNIX = "\u{feff}Milch\nBrot\nÄpfel\n";

/** An amount turned around by an invisible right-to-left override, next to a zero-width space. */
const INVOICE = "Rechnung 2026-117\nBetrag: 120 €\nZahlbar bis 15.12.\n";
const INVOICE_CHANGED = "Rechnung 2026-117\nBetrag: \u202E021\u202C €\nZahlbar\u200B bis 15.12.\n";

function bytes(text: string): number {
  return new TextEncoder().encode(text).length;
}

/**
 * A stand-in for the SHA-256 the engine sends: 64 hex digits that differ for different contents
 * (FNV-1a, repeated); the mock only compares them.
 */
function stampOf(content: string): string {
  let hash = 0x811c9dc5;
  for (const char of content) {
    hash = Math.imul(hash ^ (char.codePointAt(0) ?? 0), 0x01000193) >>> 0;
  }
  return hash.toString(16).padStart(8, "0").repeat(8);
}

/**
 * The scenario "compare": texts (one with two copies, one copy from a device the engine does not
 * name, one that differs only in line ends and a byte order mark, one with invisible characters)
 * next to the image and the document of every scenario.
 */
export function compareConflicts(now: Millis): ConflictGroup[] {
  return [
    {
      id: "c3",
      folderId: "f-main",
      folderName: "Hangar Drive",
      path: "Reisen",
      kind: "content",
      compare: "text",
      versions: [
        {
          id: "c3-a",
          name: "Reiseplan.txt",
          device: OTHER_DEVICE,
          modified: now - 25 * MINUTE,
          size: bytes(TRIP),
          original: true,
        },
        {
          id: "c3-b",
          name: `Reiseplan (Konflikt ${THIS_DEVICE} 2026-12-03).txt`,
          device: THIS_DEVICE,
          modified: now - 22 * MINUTE,
          size: bytes(TRIP_CHANGED),
          original: false,
        },
      ],
    },
    {
      id: "c4",
      folderId: "f-main",
      folderName: "Hangar Drive",
      path: "Schule",
      kind: "content",
      compare: "text",
      versions: [
        {
          id: "c4-a",
          name: "Protokoll.md",
          device: OTHER_DEVICE,
          modified: now - 3 * HOUR,
          size: bytes(MINUTES),
          original: true,
        },
        {
          id: "c4-b",
          name: `Protokoll (Konflikt ${THIS_DEVICE} 2026-12-03).md`,
          device: THIS_DEVICE,
          modified: now - 3 * HOUR + 4 * MINUTE,
          size: bytes(MINUTES_A),
          original: false,
        },
        {
          id: "c4-c",
          name: "Protokoll (Konflikt Tablet 2026-12-03).md",
          device: "",
          modified: now - 3 * HOUR + 9 * MINUTE,
          size: bytes(MINUTES_B),
          original: false,
        },
      ],
    },
    {
      id: "c5",
      folderId: "f-main",
      folderName: "Hangar Drive",
      path: "",
      kind: "content",
      compare: "text",
      versions: [
        {
          id: "c5-a",
          name: "Einkauf.txt",
          device: OTHER_DEVICE,
          modified: now - 2 * HOUR,
          size: bytes(SHOPPING),
          original: true,
        },
        {
          id: "c5-b",
          name: `Einkauf (Konflikt ${THIS_DEVICE} 2026-12-03).txt`,
          device: THIS_DEVICE,
          modified: now - 2 * HOUR + MINUTE,
          size: bytes(SHOPPING_UNIX),
          original: false,
        },
      ],
    },
    {
      id: "c6",
      folderId: "f-main",
      folderName: "Hangar Drive",
      path: "Belege",
      kind: "content",
      compare: "text",
      versions: [
        {
          id: "c6-a",
          name: "Rechnung.txt",
          device: OTHER_DEVICE,
          modified: now - 5 * HOUR,
          size: bytes(INVOICE),
          original: true,
        },
        {
          id: "c6-b",
          name: `Rechnung (Konflikt ${THIS_DEVICE} 2026-12-03).txt`,
          device: THIS_DEVICE,
          modified: now - 5 * HOUR + 2 * MINUTE,
          size: bytes(INVOICE_CHANGED),
          original: false,
        },
      ],
    },
    ...conflicts(now),
  ];
}

/** What a version becomes once it changes on the disk after it was compared. */
const EDITED = "\nNachträglich geändert.\n";

/**
 * What `compareConflict` answers for the original of `groupId` and its copy `versionId`;
 * `edited` names the versions that changed on the disk since the list.
 */
export function comparison(
  groupId: string,
  versionId: string,
  edited: ReadonlySet<string> = new Set(),
): ConflictComparison {
  const texts = (originalId: string, original: string, other: string): ConflictComparison => {
    const [left, right] = [
      edited.has(originalId) ? original + EDITED : original,
      edited.has(versionId) ? other + EDITED : other,
    ];
    return {
      kind: "text",
      original: left,
      other: right,
      stamps: { original: stampOf(left), other: stampOf(right) },
    };
  };
  switch (`${groupId}:${versionId}`) {
    case "c2:c2-b":
      return {
        kind: "image",
        original: BEACH,
        other: BEACH_CHANGED,
        stamps: {
          original: stampOf(BEACH + String(edited.has("c2-a"))),
          other: stampOf(BEACH_CHANGED + String(edited.has("c2-b"))),
        },
      };
    case "c3:c3-b":
      return texts("c3-a", TRIP, TRIP_CHANGED);
    case "c4:c4-b":
      return texts("c4-a", MINUTES, MINUTES_A);
    case "c4:c4-c":
      return texts("c4-a", MINUTES, MINUTES_B);
    case "c5:c5-b":
      return texts("c5-a", SHOPPING, SHOPPING_UNIX);
    case "c6:c6-b":
      return texts("c6-a", INVOICE, INVOICE_CHANGED);
    default:
      return { kind: "unavailable", reason: "unsupported" };
  }
}

export function nameIssues(): NameIssue[] {
  return [
    {
      id: "n1",
      folderId: "f-main",
      folderName: "Hangar Drive",
      dir: "Projekte",
      name: "Budget: Q1.xlsx",
      reason: { kind: "char", char: ":" },
      device: "MacBook",
    },
    {
      id: "n2",
      folderId: "f-main",
      folderName: "Hangar Drive",
      dir: "",
      name: "CON.txt",
      reason: { kind: "reserved", name: "CON" },
      device: "MacBook",
    },
    {
      id: "n3",
      folderId: "f-photos",
      folderName: "Fotos",
      dir: "Urlaub",
      name: "Notizen.",
      reason: { kind: "trailing" },
      device: "MacBook",
    },
    {
      id: "n4",
      folderId: "f-photos",
      folderName: "Fotos",
      dir: "",
      name: "Neu",
      reason: { kind: "cannotCreate" },
      device: OTHER_DEVICE,
    },
  ];
}

/** Generated directories a scan found (the `generated` scenario). */
export function generated(): GeneratedEntry[] {
  return [
    { id: "g-web-modules", path: "web/node_modules", kind: "nodeModules", files: null },
    { id: "g-target", path: "target", kind: "cacheTag", files: null },
    { id: "g-venv", path: "tools/.venv", kind: "pythonEnv", files: null },
  ];
}

/** More generated directories than the banner names (the `generatedMany` scenario). */
export function generatedMany(): GeneratedEntry[] {
  return [
    ...generated(),
    { id: "g-app-modules", path: "app/node_modules", kind: "nodeModules", files: null },
    { id: "g-docs-cache", path: "docs/.cache", kind: "cacheTag", files: null },
  ];
}

/** Directories this device excludes (the `excluded` scenario). */
export function exclusions(): GeneratedEntry[] {
  return [
    { id: "x-web-modules", path: "web/node_modules", kind: "nodeModules", files: null },
    { id: "x-target", path: "target", kind: "cacheTag", files: null },
  ];
}

export function notSynced(): NotSyncedEntry[] {
  return [
    { path: "Projekte\\Verknüpfung zu Server.lnk", reason: "link", until: null },
    { path: "Projekte\\Archiv", reason: "link", until: null },
    { path: "desktop.ini", reason: "system", until: null },
  ];
}

/** The notes folder of Hangar Note (`notesFolder`), whose entries beyond its limits stay here. */
export const NOTES_FOLDER_ID = "f-notes";

/** Entries of the notes folder beyond its profile's limits: one too large, one too many. */
export function notesNotSynced(): NotSyncedEntry[] {
  return [
    { path: "Anhänge\\Scan Mietvertrag.pdf", reason: "tooLargeForNotes", until: null },
    { path: "Rezepte\\Brot.md", reason: "tooLargeForNotes", until: null },
  ];
}

/** Files held back for looking encrypted, the first going out in five hours. */
export function heldFiles(now: Millis, count: number): NotSyncedEntry[] {
  return Array.from({ length: count }, (_, i) => ({
    path: `Projekte\\Angebot ${String(i + 1)}.docx`,
    reason: "suspicious" as const,
    until: now + (5 + i) * 60 * 60 * 1000,
  }));
}

export function timeline(now: Millis, folderId: string): TimelineEntry[] {
  const other = folderId === "f-photos" ? "Alter Laptop" : OTHER_DEVICE;
  return [
    {
      id: "t1",
      at: now - 25 * MINUTE,
      device: THIS_DEVICE,
      changed: 3,
      added: 0,
      deleted: 0,
      reanchored: false,
    },
    {
      id: "t2",
      at: now - 3 * HOUR,
      device: other,
      changed: 0,
      added: 12,
      deleted: 0,
      reanchored: false,
    },
    {
      id: "t3",
      at: now - 5 * HOUR,
      device: THIS_DEVICE,
      changed: 1,
      added: 1,
      deleted: 0,
      reanchored: true,
    },
    {
      id: "t4",
      at: now - DAY - 6 * HOUR,
      device: other,
      changed: 0,
      added: 0,
      deleted: 1,
      reanchored: false,
    },
    {
      id: "t5",
      at: now - DAY - 9 * HOUR,
      device: THIS_DEVICE,
      changed: 4,
      added: 2,
      deleted: 0,
      reanchored: false,
    },
    {
      id: "t6",
      at: now - 3 * DAY,
      device: other,
      changed: 2,
      added: 0,
      deleted: 3,
      reanchored: false,
    },
    {
      id: "t7",
      at: now - 6 * DAY,
      device: THIS_DEVICE,
      changed: 0,
      added: 40,
      deleted: 0,
      reanchored: false,
    },
  ];
}

/** The tree of one version; older versions differ more from now. */
export function tree(entryId: string): TreeNode[] {
  const age = Number(entryId.slice(1)) || 1;
  const nodes: TreeNode[] = [
    { path: "Projekte", name: "Projekte", depth: 0, kind: "dir", diff: "same" },
    {
      path: "Projekte/Bericht.docx",
      name: "Bericht.docx",
      depth: 1,
      kind: "file",
      diff: "different",
    },
    { path: "Projekte/Plan.xlsx", name: "Plan.xlsx", depth: 1, kind: "file", diff: "same" },
    {
      path: "Projekte/Skizze.png",
      name: "Skizze.png",
      depth: 1,
      kind: "file",
      diff: age > 2 ? "different" : "same",
    },
    { path: "Kunden", name: "Kunden", depth: 0, kind: "dir", diff: "same" },
    {
      path: "Kunden/Angebot Müller.pdf",
      name: "Angebot Müller.pdf",
      depth: 1,
      kind: "file",
      diff: age > 3 ? "missing" : "same",
    },
    { path: "Kunden/Vertrag.pdf", name: "Vertrag.pdf", depth: 1, kind: "file", diff: "same" },
    { path: "Notizen.txt", name: "Notizen.txt", depth: 0, kind: "file", diff: "missing" },
    {
      path: "Einkauf.md",
      name: "Einkauf.md",
      depth: 0,
      kind: "file",
      diff: age > 1 ? "newer" : "same",
    },
  ];
  return nodes;
}

export function trash(now: Millis): TrashItem[] {
  return [
    {
      id: "x1",
      name: "Notizen.txt",
      dir: "",
      deletedAt: now - DAY - 2 * HOUR,
      device: THIS_DEVICE,
    },
    { id: "x2", name: "Alt.pdf", dir: "Projekte", deletedAt: now - 6 * DAY, device: OTHER_DEVICE },
    {
      id: "x3",
      name: "Entwurf 3.docx",
      dir: "Projekte/Entwürfe",
      deletedAt: now - 9 * DAY,
      device: OTHER_DEVICE,
    },
    {
      id: "x4",
      name: "Rechnung 2025-11.pdf",
      dir: "Kunden",
      deletedAt: now - 15 * DAY,
      device: THIS_DEVICE,
    },
  ];
}

/**
 * A week of changes, newest first, matching the timeline's entries; the deleted ones that are
 * still gone carry the trash items of `trash`, so restoring in one place shows in the other.
 */
export function changes(now: Millis): ChangeEntry[] {
  const row = (
    n: number,
    path: string,
    change: ChangeEntry["change"],
    at: Millis,
    device: string,
    beforeId: string,
    extra: Partial<ChangeEntry> = {},
  ): ChangeEntry => ({
    id: `c${String(n)}`,
    path,
    name: path.split("/").pop() ?? path,
    kind: "file",
    change,
    from: null,
    fromName: null,
    device,
    at,
    beforeId,
    trashId: null,
    ...extra,
  });
  return [
    row(1, "Projekte/Bericht.docx", "changed", now - 25 * MINUTE, THIS_DEVICE, "t2"),
    row(2, "Projekte/Skizze.png", "added", now - 3 * HOUR, OTHER_DEVICE, "t3"),
    row(3, "Projekte/Plan 2.xlsx", "renamed", now - 3 * HOUR, OTHER_DEVICE, "t3", {
      from: "Plan.xlsx",
    }),
    row(4, "Notizen.txt", "deleted", now - DAY - 2 * HOUR, THIS_DEVICE, "t5", { trashId: "x1" }),
    row(5, "Archiv", "moved", now - DAY - 9 * HOUR, THIS_DEVICE, "t6", {
      kind: "dir",
      from: "Projekte",
    }),
    row(6, "Kunden/Angebot Müller.pdf", "deleted", now - 3 * DAY, "", "t7"),
    row(7, "Projekte/Alt.pdf", "deleted", now - 6 * DAY, OTHER_DEVICE, "t7", { trashId: "x2" }),
    row(8, "Kunden/Einkauf 2025.md", "moved", now - 6 * DAY, THIS_DEVICE, "t7", {
      from: "",
      fromName: "Einkauf.md",
    }),
  ];
}

export function massDeleteList(count: number): string[] {
  return Array.from(
    { length: count },
    (_, i) => `Urlaub/Urlaub ${String(i + 1).padStart(3, "0")}.jpg`,
  );
}

const CROCKFORD = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/** A fresh recovery code: 32 characters, the first one `D` like every Drive code. */
export function recoveryCode(random: () => number): string[] {
  const chars = ["D"];
  while (chars.length < 32) chars.push(CROCKFORD[Math.floor(random() * 32)] ?? "0");
  const groups: string[] = [];
  for (let i = 0; i < 32; i += 4) groups.push(chars.slice(i, i + 4).join(""));
  return groups;
}

export function numberRows(seed: number): NumberRows {
  const groups: string[] = [];
  let value = seed;
  for (let i = 0; i < 6; i += 1) {
    value = (value * 48271 + 12345) % 2147483647;
    groups.push(String(value % 100000).padStart(5, "0"));
  }
  return { groups };
}

/** A matrix as the SVG document the engine sends next to it (`PairingOffer.qrSvg`). */
export function qrSvg(matrix: QrMatrix): string {
  const quiet = 4;
  const full = matrix.size + quiet * 2;
  let d = "";
  for (let y = 0; y < matrix.size; y += 1) {
    for (let x = 0; x < matrix.size; x += 1) {
      if (matrix.modules[y * matrix.size + x] === "1") {
        d += `M${String(x + quiet)} ${String(y + quiet)}h1v1h-1z`;
      }
    }
  }
  const box = String(full);
  return (
    `<?xml version="1.0" standalone="yes"?>` +
    `<svg xmlns="http://www.w3.org/2000/svg" version="1.1" width="${box}" height="${box}" ` +
    `viewBox="0 0 ${box} ${box}" shape-rendering="crispEdges">` +
    `<rect width="${box}" height="${box}" fill="#ffffff"/><path d="${d}" fill="#000000"/></svg>`
  );
}

/** A pattern that looks like a QR code (finder patterns, timing, noise); not decodable. */
export function fakeQr(seed: number): QrMatrix {
  const size = 29;
  const cells: boolean[] = [];
  let value = seed;
  const finder = (x: number, y: number, ox: number, oy: number): boolean | null => {
    const dx = x - ox;
    const dy = y - oy;
    if (dx < -1 || dy < -1 || dx > 7 || dy > 7) return null;
    if (dx === -1 || dy === -1 || dx === 7 || dy === 7) return false;
    const ring = Math.max(Math.abs(dx - 3), Math.abs(dy - 3));
    return ring !== 2;
  };
  for (let y = 0; y < size; y += 1) {
    for (let x = 0; x < size; x += 1) {
      const fixed = finder(x, y, 0, 0) ?? finder(x, y, size - 7, 0) ?? finder(x, y, 0, size - 7);
      if (fixed !== null) {
        cells.push(fixed);
      } else if (x === 6 || y === 6) {
        cells.push((x + y) % 2 === 0);
      } else {
        value = (value * 1103515245 + 12345) % 2147483648;
        cells.push(value % 7 < 3);
      }
    }
  }
  return { size, modules: cells.map((dark) => (dark ? "1" : "0")).join("") };
}
