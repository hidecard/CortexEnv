// Sign-in view. Credentials are verified with GET /v1/executions
// (there is no /v1/me endpoint); the session is saved to sessionStorage
// only and cleared on logout or tab close.

import { ApiError } from "../api/errors";
import { loadSession, orgHistory, saveSession, type Session } from "../auth/session";
import { el } from "../analysis/render";
import type { AppContext } from "../state";

export function renderLogin(ctx: AppContext, container: HTMLElement): void {
  const { i18n } = ctx;
  const t = (id: Parameters<typeof i18n.t>[0]) => i18n.t(id);
  container.innerHTML = "";

  const card = el("div", { class: "card login-card" });
  card.appendChild(el("h2", {}, t("login.title")));
  card.appendChild(el("p", { class: "muted" }, t("login.hint")));

  const form = el("form", { class: "form" }) as HTMLFormElement;
  form.addEventListener("submit", (e) => e.preventDefault());

  const existing = loadSession();

  const urlLabel = el("label", { for: "login-url" }, t("login.serverUrl"));
  const urlInput = el("input", {
    id: "login-url",
    type: "url",
    placeholder: "http://127.0.0.1:8080",
    autocomplete: "off",
  }) as HTMLInputElement;
  urlInput.value = existing?.baseUrl ?? "";
  form.append(urlLabel, urlInput, el("p", { class: "hint" }, t("login.serverUrlHint")));

  const kindLabel = el("label", { for: "login-kind" }, t("login.authKind"));
  const kindSelect = el("select", { id: "login-kind" }) as HTMLSelectElement;
  for (const [value, label] of [
    ["api-key", t("login.apiKey")],
    ["jwt", t("login.jwt")],
  ] as const) {
    const opt = el("option", { value }, label) as HTMLOptionElement;
    kindSelect.appendChild(opt);
  }
  kindSelect.value = existing?.auth.kind ?? "api-key";
  form.append(kindLabel, kindSelect);

  const credLabel = el("label", { for: "login-cred" }, t("login.credential"));
  const credInput = el("input", {
    id: "login-cred",
    type: "password",
    autocomplete: "off",
  }) as HTMLInputElement;
  form.append(credLabel, credInput, el("p", { class: "hint" }, t("login.credentialHint")));

  const orgLabel = el("label", { for: "login-org" }, t("login.org"));
  const orgInput = el("input", {
    id: "login-org",
    type: "text",
    list: "org-history",
    autocomplete: "off",
  }) as HTMLInputElement;
  orgInput.value = existing?.org ?? "default";
  const datalist = el("datalist", { id: "org-history" });
  for (const org of orgHistory()) {
    datalist.appendChild(el("option", { value: org }));
  }
  form.append(orgLabel, orgInput, datalist, el("p", { class: "hint" }, t("login.orgHint")));

  const projLabel = el("label", { for: "login-project" }, t("login.project"));
  const projInput = el("input", { id: "login-project", type: "text", autocomplete: "off" }) as HTMLInputElement;
  projInput.value = existing?.project ?? "default";
  form.append(projLabel, projInput);

  const errorBox = el("p", { class: "error-text", role: "alert" });
  errorBox.hidden = true;
  const submit = el("button", { type: "submit", class: "btn btn-primary" }, t("login.signIn")) as HTMLButtonElement;
  form.append(errorBox, submit);
  form.appendChild(el("p", { class: "hint" }, t("login.sessionNote")));

  form.addEventListener("submit", async () => {
    const credential = credInput.value.trim();
    if (!credential) {
      errorBox.textContent = t("login.invalid");
      errorBox.hidden = false;
      return;
    }
    submit.disabled = true;
    submit.textContent = t("login.signingIn");
    errorBox.hidden = true;
    const baseUrl = urlInput.value.trim();
    const session: Session = {
      baseUrl,
      auth: {
        kind: kindSelect.value === "jwt" ? "jwt" : "api-key",
        credential,
      },
      org: orgInput.value.trim() || "default",
      project: projInput.value.trim() || "default",
      loggedInAt: new Date().toISOString(),
    };
    ctx.client.setBaseUrl(baseUrl);
    ctx.client.setAuth(session.auth);
    try {
      // Verify the credential: list one execution. 200 = accepted.
      await ctx.client.listExecutions(1);
      saveSession(session);
      ctx.setSession(session);
      ctx.navigate("analysis");
    } catch (err) {
      if (err instanceof ApiError && err.kind === "unauthorized") {
        errorBox.textContent = t("login.invalid");
      } else if (err instanceof ApiError && err.kind === "network") {
        errorBox.textContent = t("login.unreachable");
      } else {
        errorBox.textContent = ctx.i18n.error(err instanceof ApiError ? err.kind : "unknown");
      }
      errorBox.hidden = false;
      ctx.client.setAuth(null);
    } finally {
      submit.disabled = false;
      submit.textContent = t("login.signIn");
    }
  });

  card.appendChild(form);
  container.appendChild(card);
}
