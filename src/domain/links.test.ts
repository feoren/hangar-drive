import { describe, expect, it } from "vitest";

import { cleanLink, findInvite, groupHex, linkKind } from "./links";

describe("linkKind", () => {
  it.each([
    ["https://drive.example.org/join#k7Qm2xR9", "invite"],
    ["https://drive.example.org/join#k7Qm2xR9.3f9a12c0.pinQ", "invite"],
    ["https://example.org/drive/join#token", "invite"],
    ["  https://drive.example.org/join#tok  ", "invite"],
    ["http://localhost:8080/join#tok", "invite"],
    ["hangar-drive://join#tok.3f9a@https://drive.example.org/", "invite"],
    ["HANGAR-DRIVE://pair#Z4mK8q", "pair"],
    ["hangar-drive://pair#Z4mK8q", "pair"],
    ["hangar-drive://recover#AQID", "recover"],
    ["hangar-drive://recover#AQ\nID", "recover"],
  ])("reads %s as %s", (text, kind) => {
    expect(linkKind(text)).toBe(kind);
  });

  it.each([
    "",
    "kein Link",
    "https://drive.example.org/join",
    "https://drive.example.org/join#",
    "https://drive.example.org/other#x",
    "hangar-drive://pair",
    "hangar-drive://pair#",
    "hangar-drive://update#x",
    "ftp://drive.example.org/join#x",
    // A proposed folder is the shell's alone (ADR 0004); the window never routes it.
    "hangar-drive://add-folder?path=C%3A%5Cmarker",
    "hangar-drive://add-folder?path=%2Fhome%2Fmarker#join",
  ])("refuses %s", (text) => {
    expect(linkKind(text)).toBeNull();
  });
});

describe("cleanLink", () => {
  it("removes white space a printed or mailed link picks up", () => {
    expect(cleanLink(" hangar-drive://recover#AQID\n  BAUG \t")).toBe(
      "hangar-drive://recover#AQIDBAUG",
    );
  });
});

describe("groupHex", () => {
  it("groups an ID by four for comparing", () => {
    expect(groupHex("3F9A12C08B7E44D1A0B2C3D4E5F60718")).toBe(
      "3f9a 12c0 8b7e 44d1 a0b2 c3d4 e5f6 0718",
    );
  });
});

describe("findInvite", () => {
  const TOKEN = "k7Qm2xR9k7Qm2xR9k7Qm2x";
  const ID = "3f9a12c08b7e44d1a0b2c3d4e5f60718";
  const PIN = `${"Zp3Q".repeat(10)}Zp3`;
  const PLAIN = `https://drive.example.org/join#${TOKEN}`;
  const FULL = `https://drive.example.org/join#${TOKEN}.${ID}.${PIN}`;

  it.each([
    [`Hier ist dein Link: ${PLAIN}. Viele Grüße`, PLAIN],
    [`Hier ist dein Link: ${PLAIN}\nViele Grüße`, PLAIN],
    [`Dein Zugang (${FULL}), bis bald!`, FULL],
    [`<${FULL}>`, FULL],
    [`„${PLAIN}“`, PLAIN],
    [
      `Link: https://example.org/drive/join#${TOKEN}.${ID}; gültig 7 Tage`,
      `https://example.org/drive/join#${TOKEN}.${ID}`,
    ],
    [
      `Öffne hangar-drive://join#${TOKEN}.${ID}@https://example.org/drive/. Danke`,
      `hangar-drive://join#${TOKEN}.${ID}@https://example.org/drive/`,
    ],
  ])("takes the whole invite out of %s", (text, invite) => {
    expect(findInvite(text)).toBe(invite);
  });

  it.each([
    // Not complete: a token of another length, an ID cut short or broken over a line.
    ["a short token", "Link: https://drive.example.org/join#k7Qm2xR9 danke"],
    ["a long token", `Link: https://drive.example.org/join#${TOKEN}x danke`],
    ["an ID cut short", `Link: https://drive.example.org/join#${TOKEN}.3f9a12c0 danke`],
    ["an ID on the next line", `Link: https://drive.example.org/join#${TOKEN}\n.${ID} danke`],
    ["a pin on the next line", `Link: https://drive.example.org/join#${TOKEN}.${ID}\n.${PIN}`],
    ["no invite at all", "Einkaufsliste: Milch, Brot"],
    ["a pairing link", "Koppeln: hangar-drive://pair#Z4mK8q bitte"],
  ])("leaves %s alone", (_, text) => {
    expect(findInvite(text)).toBeNull();
  });

  it("takes no part of the text after the address into a deep link", () => {
    const text = `hangar-drive://join#${TOKEN}.${ID}@https://drive.example.org/,Notiz`;
    expect(findInvite(text)).toBe(`hangar-drive://join#${TOKEN}.${ID}@https://drive.example.org/`);
  });

  it("answers at once for a pasted text that is far too long to be a message", () => {
    const text = "http://a".repeat(40_000);
    const started = performance.now();
    expect(findInvite(text)).toBeNull();
    expect(performance.now() - started).toBeLessThan(100);
  });

  it("searches a long text up to the limit without a pause", () => {
    const text = "http://a/b".repeat(1_600);
    const started = performance.now();
    expect(findInvite(text)).toBeNull();
    expect(performance.now() - started).toBeLessThan(100);
  });
});
