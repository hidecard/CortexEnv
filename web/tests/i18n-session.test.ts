import { afterEach, describe, expect, it, vi } from "vitest";
import { I18n, MESSAGES, type Locale, type MessageId } from "../src/i18n";

describe("i18n dictionaries", () => {
  it("every English key exists in Burmese", () => {
    const enKeys = Object.keys(MESSAGES.en) as MessageId[];
    const missing = enKeys.filter((k) => !(k in MESSAGES.my));
    expect(missing).toEqual([]);
  });

  it("no message is empty in either locale", () => {
    for (const locale of ["en", "my"] as Locale[]) {
      for (const [key, value] of Object.entries(MESSAGES[locale])) {
        expect(value.length, `${locale}:${key}`).toBeGreaterThan(0);
      }
    }
  });

  it("falls back to English for a missing key", () => {
    const i18n = new I18n("my");
    // @ts-expect-error testing fallback with a bogus key
    expect(i18n.t("no.such.key")).toBe("no.such.key");
  });

  it("returns Burmese for known keys in my locale", () => {
    const i18n = new I18n("my");
    expect(i18n.t("nav.logout")).toBe("ထွက်ရန်");
    expect(i18n.t("run.run")).toBe("လေ့လာမှု run မည်");
    expect(i18n.t("error.timed_out")).toContain("အချိန်ကန့်သတ်ချက်");
  });

  it("error() maps kinds to plain-language messages", () => {
    const i18n = new I18n("en");
    expect(i18n.error("timed_out")).toContain("time limit");
    expect(i18n.error("isolation_unavailable")).toContain("isolated environment");
    expect(i18n.error("not_found")).toContain("not found");
  });
});

describe("session storage rules", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  function stubStorage() {
    const store = new Map<string, string>();
    const storage = {
      getItem: (k: string) => store.get(k) ?? null,
      setItem: (k: string, v: string) => {
        store.set(k, v);
      },
      removeItem: (k: string) => {
        store.delete(k);
      },
      clear: () => store.clear(),
      key: (i: number) => [...store.keys()][i] ?? null,
      length: 0,
    };
    vi.stubGlobal("sessionStorage", storage);
    vi.stubGlobal("localStorage", storage);
    return store;
  }

  it("round-trips a session through sessionStorage only", async () => {
    const store = stubStorage();
    const { saveSession, loadSession, clearSession } = await import("../src/auth/session");
    saveSession({
      baseUrl: "",
      auth: { kind: "api-key", credential: "secret-key" },
      org: "acme",
      project: "sales",
      loggedInAt: "2026-12-09T00:00:00.000Z",
    });
    expect(store.has("cortexenv.session.v1")).toBe(true);
    const loaded = loadSession();
    expect(loaded?.auth.credential).toBe("secret-key");
    expect(loaded?.org).toBe("acme");
    clearSession();
    expect(loadSession()).toBeNull();
  });

  it("rejects malformed stored sessions", async () => {
    stubStorage();
    const { loadSession } = await import("../src/auth/session");
    sessionStorage.setItem("cortexenv.session.v1", JSON.stringify({ baseUrl: "" }));
    expect(loadSession()).toBeNull();
    sessionStorage.setItem("cortexenv.session.v1", "not json");
    expect(loadSession()).toBeNull();
  });
});
