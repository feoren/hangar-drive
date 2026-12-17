import { describe, expect, it } from "vitest";

import { readKeyText, shortAddress } from "./keyFile";

const KEY = "D7KQ M2XP 9H4T RW8C ZB3N F6JA Q1VE K5SY";
const LINK = "hangar-drive://recover#AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA";
const GROUPED = "hangar-drive://recover# AQID BAUG BwgJ CgsM DQ4P EBES ExQV FhcY GRob HB0e HyA";

/** A file as versions up to 0.3.1 wrote it on Windows: the key first, IDs in hex groups. */
const OLD_FILE = [
  "Hangar Drive: Wiederherstellungsblatt",
  "",
  `Wiederherstellungscode: ${KEY}`,
  "Server: https://drive.example.org/",
  "Servernummer: 5e5e 5e5e 5e5e 5e5e 5e5e 5e5e 5e5e 5e5e",
  "Kontonummer: ac12 3456 7890 1234 5678 9012 3456 7890",
  "Prüfwert: 6161 6161 6161 6161 6161 6161 6161 6161 6161 6161 6161 6161 6161 6161 6161 6161",
  `Link: ${GROUPED}`,
  "Erstellt am: 3. März 2026",
  "Gerät: Arbeitslaptop",
  "",
  "Mit diesem Code holst du deine Dateien zurück.",
].join("\r\n");

describe("readKeyText", () => {
  it("reads a file in the old format", () => {
    expect(readKeyText(OLD_FILE)).toEqual({
      link: LINK,
      key: KEY,
      address: "https://drive.example.org/",
    });
  });

  it("reads a file whatever its order and its line ends, with a byte order mark", () => {
    const turned = `\uFEFF${OLD_FILE.split("\r\n").reverse().join("\n")}`;
    expect(readKeyText(turned)).toEqual({
      link: LINK,
      key: KEY,
      address: "https://drive.example.org/",
    });
  });

  it("never takes an ID of the sheet for the key", () => {
    const without = OLD_FILE.replace(KEY, "");
    expect(readKeyText(without).key).toBeNull();
  });

  it("reads a key alone, however it was typed", () => {
    for (const typed of [
      KEY,
      KEY.replaceAll(" ", ""),
      KEY.toLowerCase(),
      KEY.replaceAll(" ", "-"),
      "D7KQ M2XP 9H4T RW8C\nZB3N F6JA Q1VE K5SY",
    ]) {
      expect(readKeyText(typed), typed).toEqual({ link: null, key: KEY, address: null });
    }
  });

  it("reads a link broken over lines, with the key after it", () => {
    const half = Math.floor(LINK.length / 2);
    const broken = `${LINK.slice(0, half)}\n  ${LINK.slice(half)}\n${KEY}`;
    expect(readKeyText(broken)).toEqual({ link: LINK, key: KEY, address: null });
  });

  it("finds nothing in another text, an incomplete key or another link", () => {
    for (const other of [
      "Einkaufsliste: Milch, Brot",
      "",
      KEY.slice(0, 30),
      `${KEY} AAAA`,
      "https://drive.example.org/join#k7Qm2xR9",
      "hangar-drive://recover#",
    ]) {
      expect(readKeyText(other), other).toEqual({ link: null, key: null, address: null });
    }
  });
});

describe("shortAddress", () => {
  it("drops what nobody says aloud, but keeps port, path and an insecure scheme", () => {
    expect(shortAddress(" https://drive.example.org/ ")).toBe("drive.example.org");
    expect(shortAddress("HTTPS://example.org:8443/drive/")).toBe("example.org:8443/drive");
    expect(shortAddress("http://example.org")).toBe("http://example.org");
  });
});
