// English / Burmese localization. Dictionaries are keyed by message id;
// missing keys fall back to English, then to the key itself.
// Language preference is stored in localStorage (not a credential, so
// localStorage is fine); it defaults to the browser language when it is
// Burmese, otherwise English.

export type Locale = "en" | "my";

const LANG_KEY = "cortexenv.lang.v1";

export function detectLocale(): Locale {
  try {
    const saved = localStorage.getItem(LANG_KEY);
    if (saved === "en" || saved === "my") return saved;
  } catch {
    // ignore
  }
  if (typeof navigator !== "undefined" && navigator.language.toLowerCase().startsWith("my")) {
    return "my";
  }
  return "en";
}

export function saveLocale(locale: Locale): void {
  try {
    localStorage.setItem(LANG_KEY, locale);
  } catch {
    // ignore
  }
}

export type MessageId =
  | "app.title"
  | "app.tagline"
  | "nav.analysis"
  | "nav.history"
  | "nav.usage"
  | "nav.data"
  | "nav.login"
  | "nav.logout"
  | "login.title"
  | "login.hint"
  | "login.serverUrl"
  | "login.serverUrlHint"
  | "login.authKind"
  | "login.apiKey"
  | "login.jwt"
  | "login.credential"
  | "login.credentialHint"
  | "login.org"
  | "login.orgHint"
  | "login.project"
  | "login.signIn"
  | "login.signingIn"
  | "login.invalid"
  | "login.unreachable"
  | "login.sessionNote"
  | "workspace.title"
  | "workspace.name"
  | "workspace.create"
  | "workspace.empty"
  | "upload.title"
  | "upload.dropHint"
  | "upload.choose"
  | "upload.tooBig"
  | "upload.badType"
  | "upload.badParquet"
  | "upload.badCsv"
  | "upload.badJson"
  | "upload.embedTooBig"
  | "upload.parquetNote"
  | "upload.remove"
  | "upload.rows"
  | "upload.columns"
  | "chat.title"
  | "chat.placeholder"
  | "chat.send"
  | "chat.attachHint"
  | "chat.composerNote"
  | "chat.parquetNoCodegen"
  | "chat.activity"
  | "chat.noDataset"
  | "run.run"
  | "run.running"
  | "run.stop"
  | "run.retry"
  | "run.rerun"
  | "run.cancelled"
  | "run.codeLabel"
  | "run.timeoutLabel"
  | "run.editCodeHint"
  | "console.title"
  | "console.waiting"
  | "console.liveNote"
  | "console.stdout"
  | "console.stderr"
  | "console.streamNote"
  | "results.title"
  | "results.empty"
  | "results.table"
  | "results.download"
  | "results.open"
  | "results.draft"
  | "results.final"
  | "results.finalHint"
  | "approval.title"
  | "approval.none"
  | "approval.approve"
  | "approval.deny"
  | "approval.refresh"
  | "approval.requestFinal"
  | "approval.finalRequested"
  | "approval.expires"
  | "history.title"
  | "history.search"
  | "history.filterAll"
  | "history.empty"
  | "history.loadMore"
  | "history.delete"
  | "history.deleteConfirm"
  | "history.view"
  | "history.export"
  | "usage.title"
  | "usage.unavailable"
  | "usage.unavailableHint"
  | "usage.jobsTotal"
  | "usage.jobsByState"
  | "usage.artifactsUp"
  | "usage.artifactsDown"
  | "usage.authFailures"
  | "usage.timeouts"
  | "usage.queueDepth"
  | "usage.inFlight"
  | "usage.defaultsNote"
  | "data.title"
  | "data.exportHistory"
  | "data.exportHint"
  | "data.deleteJob"
  | "data.clearLocal"
  | "data.clearLocalHint"
  | "data.cleared"
  | "error.invalid_request"
  | "error.unauthorized"
  | "error.forbidden"
  | "error.not_found"
  | "error.conflict"
  | "error.rate_limited"
  | "error.quota_exceeded"
  | "error.capacity"
  | "error.timed_out"
  | "error.isolation_unavailable"
  | "error.runtime_failure"
  | "error.server_error"
  | "error.network"
  | "error.unknown"
  | "common.retry"
  | "common.close"
  | "common.details"
  | "common.loading"
  | "common.language"
  | "common.seconds"
  | "common.bytes"
  | "common.rows"
  | "common.copy"
  | "common.copied";

export const MESSAGES: Record<Locale, Record<MessageId, string>> = {
  en: {
    "app.title": "CortexEnv Analyst",
    "app.tagline": "Private AI data analysis — trusted single node",
    "nav.analysis": "Analysis",
    "nav.history": "History",
    "nav.usage": "Usage",
    "nav.data": "My data",
    "nav.login": "Sign in",
    "nav.logout": "Sign out",
    "login.title": "Sign in to CortexEnv",
    "login.hint":
      "Use the API key or JWT your administrator gave you. It is kept only in this tab's session storage and is forgotten when the tab closes.",
    "login.serverUrl": "Server URL",
    "login.serverUrlHint": "Leave empty to use this same site. The API sends no CORS headers, so a different origin will be blocked by the browser.",
    "login.authKind": "Credential type",
    "login.apiKey": "API key (X-Api-Key)",
    "login.jwt": "JWT (Bearer token)",
    "login.credential": "Credential",
    "login.credentialHint": "Never share this value. It is sent only to the server above.",
    "login.org": "Organisation",
    "login.orgHint": "A label for this session. The server decides your real organisation from the credential.",
    "login.project": "Project / workspace",
    "login.signIn": "Sign in",
    "login.signingIn": "Checking…",
    "login.invalid": "The server rejected this credential. Check the key or token and try again.",
    "login.unreachable": "Could not reach the server at that address. Is it running, and is this page served from the same origin?",
    "login.sessionNote": "Session only — closing this tab signs you out.",
    "workspace.title": "Workspace",
    "workspace.name": "Workspace name",
    "workspace.create": "Create workspace",
    "workspace.empty": "No files yet. Upload a CSV, JSON, or Parquet file to start.",
    "upload.title": "Upload data",
    "upload.dropHint": "Drop CSV, JSON, or Parquet files here, or choose files. Max 10 MB each.",
    "upload.choose": "Choose files",
    "upload.tooBig": "is too large (max 10 MB).",
    "upload.badType": "is not a supported type. Use .csv, .json, or .parquet.",
    "upload.badParquet": "does not look like a Parquet file (missing PAR1 marker).",
    "upload.badCsv": "could not be read as CSV.",
    "upload.badJson": "is not valid JSON.",
    "upload.embedTooBig": "is too large to send inside an analysis run (max 256 KB). It is kept in the workspace; use a smaller extract for now.",
    "upload.parquetNote":
      "Parquet file stored, but the server could not analyse it (unreachable, or an unreadable file). Columns and preview need a running server with the dataset endpoint; CSV and JSON are analysed in the browser.",
    "chat.parquetNoCodegen":
      "Parquet datasets can be previewed here, but code generation needs CSV or JSON — the Python runtime has no Parquet reader.",
    "upload.remove": "Remove",
    "upload.rows": "rows",
    "upload.columns": "columns",
    "chat.title": "Ask about your data",
    "chat.placeholder": "e.g. Summarise sales by region and show a bar chart…",
    "chat.send": "Compose code",
    "chat.attachHint": "Attach the dataset first — the composer reads its columns.",
    "chat.composerNote":
      "This composes editable Python from your question (template-based). There is no live AI-agent endpoint on the server yet, so review the code before running it.",
    "chat.activity": "Activity",
    "chat.noDataset": "Upload a dataset first, then ask a question about it.",
    "run.run": "Run analysis",
    "run.running": "Running…",
    "run.stop": "Stop",
    "run.retry": "Retry",
    "run.rerun": "Rerun",
    "run.cancelled": "Cancelled.",
    "run.codeLabel": "Python code (editable)",
    "run.timeoutLabel": "Timeout (seconds)",
    "run.editCodeHint": "Review and edit the code before running. Only code you trust should run — this is a trusted-node MVP, not a hostile-code sandbox.",
    "console.title": "Console",
    "console.waiting": "Run an analysis to see output here.",
    "console.liveNote": "Live status",
    "console.stdout": "stdout",
    "console.stderr": "stderr",
    "console.streamNote":
      "The server stream reports job status, not incremental output, so stdout/stderr appear when the run finishes. If the live stream drops, the app polls instead.",
    "results.title": "Results",
    "results.empty": "No results yet.",
    "results.table": "Table",
    "results.download": "Download",
    "results.open": "Open",
    "results.draft": "Draft — not final",
    "results.final": "Final — approved",
    "results.finalHint": "Results stay drafts until you approve them.",
    "approval.title": "Approvals",
    "approval.none": "No pending approvals.",
    "approval.approve": "Approve",
    "approval.deny": "Deny",
    "approval.refresh": "Refresh",
    "approval.requestFinal": "Mark result as final",
    "approval.finalRequested": "Final approval requested — approve it below.",
    "approval.expires": "expires",
    "history.title": "Execution history",
    "history.search": "Search id, code, or error…",
    "history.filterAll": "All states",
    "history.empty": "No executions yet.",
    "history.loadMore": "Load more",
    "history.delete": "Delete",
    "history.deleteConfirm": "Delete this execution? Only finished jobs can be deleted.",
    "history.view": "View",
    "history.export": "Export history (JSON)",
    "usage.title": "Usage and quota",
    "usage.unavailable": "Server metrics are not available to this account.",
    "usage.unavailableHint": "Metrics need the Operator role. Your own history is still shown below.",
    "usage.jobsTotal": "Jobs stored",
    "usage.jobsByState": "Jobs by state",
    "usage.artifactsUp": "Artifacts uploaded",
    "usage.artifactsDown": "Artifacts downloaded",
    "usage.authFailures": "Rejected sign-ins",
    "usage.timeouts": "Timed-out runs",
    "usage.queueDepth": "Jobs waiting",
    "usage.inFlight": "Runs in flight",
    "usage.defaultsNote": "Server defaults: 4 runs at once per account, 10 per organisation. Your own history counts are shown below.",
    "data.title": "My data — export and delete",
    "data.exportHistory": "Export my history",
    "data.exportHint": "Downloads the executions visible to this account as JSON.",
    "data.deleteJob": "Delete a finished job from the server from the History tab.",
    "data.clearLocal": "Clear local workspace and sign out",
    "data.clearLocalHint": "Removes uploaded files and the session credential from this browser. It does not delete anything on the server.",
    "data.cleared": "Local data cleared.",
    "error.invalid_request": "That request was not valid. Check the code and the limits, then try again.",
    "error.unauthorized": "You are not signed in, or the server rejected the credential. Sign in again.",
    "error.forbidden": "This account is not allowed to do that.",
    "error.not_found": "That job, file, or artifact was not found (or belongs to another account).",
    "error.conflict": "That conflicts with something that already exists — for example, the same idempotency key was used for a different request.",
    "error.rate_limited": "Too many requests. Please wait a moment and try again.",
    "error.quota_exceeded": "The account or organisation quota is full. Wait for a run to finish, or ask an operator for a higher limit.",
    "error.capacity": "The server has no free execution slot right now. Try again shortly.",
    "error.timed_out": "The run took longer than its time limit, so it was stopped. Try a smaller dataset or a longer timeout.",
    "error.isolation_unavailable": "The server could not start a safe isolated environment for this run, so it refused to run it. Contact an operator.",
    "error.runtime_failure": "The code could not run. Check the error details below — often a missing import or a typo.",
    "error.server_error": "The server had a problem and nothing was run.",
    "error.network": "Could not reach the server. Check that it is running and that this page is served from the same origin.",
    "error.unknown": "Something unexpected happened.",
    "common.retry": "Retry",
    "common.close": "Close",
    "common.details": "Details",
    "common.loading": "Loading…",
    "common.language": "Language",
    "common.seconds": "s",
    "common.bytes": "B",
    "common.rows": "rows",
    "common.copy": "Copy",
    "common.copied": "Copied",
  },
  my: {
    "app.title": "CortexEnv Analyst",
    "app.tagline": "ကိုယ်ပိုင် AI ဒေတာ လေ့လာခြင်း — ယုံကြည်ရသော node တစ်ခု",
    "nav.analysis": "လေ့လာခြင်း",
    "nav.history": "မှတ်တမ်း",
    "nav.usage": "အသုံးပြုမှု",
    "nav.data": "ကျွန်တော့်ဒေတာ",
    "nav.login": "ဝင်ရောက်ရန်",
    "nav.logout": "ထွက်ရန်",
    "login.title": "CortexEnv သို့ ဝင်ရောက်ပါ",
    "login.hint":
      "စီမံခန့်ခွဲသူ ပေးထားသော API key သို့မဟုတ် JWT ကို သုံးပါ။ ဤ tab ၏ session storage ထဲတွင်သာ သိမ်းထားပြီး tab ပိတ်လိုက်လျှင် ပျောက်သွားပါမည်။",
    "login.serverUrl": "ဆာဗာ လိပ်စာ",
    "login.serverUrlHint": "ဤ site နှင့် တူညီသော လိပ်စာကို သုံးရန် အလွတ်ထားပါ။ API က CORS header မပို့သဖြင့် တခြား origin ကို browser က ပိတ်ပါလိမ့်မည်။",
    "login.authKind": "အထောက်အထား အမျိုးအစား",
    "login.apiKey": "API key (X-Api-Key)",
    "login.jwt": "JWT (Bearer token)",
    "login.credential": "အထောက်အထား",
    "login.credentialHint": "ဤတန်ဖိုးကို ဘယ်သူ့ကိုမှ မမျှဝေပါနှင့်။ အထက်ပါ ဆာဗာသို့သာ ပို့ပါသည်။",
    "login.org": "အဖွဲ့အစည်း",
    "login.orgHint": "ဤ session အတွက် အညွှန်းသာ ဖြစ်ပါသည်။ တကယ့် အဖွဲ့အစည်းကို ဆာဗာက အထောက်အထားမှ ဆုံးဖြတ်ပါသည်။",
    "login.project": "ပရောဂျက် / workspace",
    "login.signIn": "ဝင်ရောက်မည်",
    "login.signingIn": "စစ်ဆေးနေသည်…",
    "login.invalid": "ဆာဗာက ဤအထောက်အထားကို လက်မခံပါ။ key သို့မဟုတ် token ကို စစ်ပြီး ပြန်ကြိုးစားပါ။",
    "login.unreachable": "ထိုလိပ်စာရှိ ဆာဗာသို့ ဆက်သွယ်၍ မရပါ။ ဆာဗာ run နေသလား၊ ဤ page ကို တူညီသော origin မှ serve လုပ်သလား စစ်ပါ။",
    "login.sessionNote": "Session သာဖြစ်သည် — tab ပိတ်လိုက်လျှင် ထွက်သွားပါမည်။",
    "workspace.title": "Workspace",
    "workspace.name": "Workspace အမည်",
    "workspace.create": "Workspace ဖန်တီးမည်",
    "workspace.empty": "ဖိုင်မရှိသေးပါ။ စတင်ရန် CSV, JSON, သို့မဟုတ် Parquet ဖိုင် တင်ပါ။",
    "upload.title": "ဒေတာ တင်မည်",
    "upload.dropHint": "CSV, JSON, သို့မဟုတ် Parquet ဖိုင်များကို ဤနေရာသို့ ချပါ၊ သို့မဟုတ် ရွေးပါ။ တစ်ခုလျှင် အများဆုံး 10 MB။",
    "upload.choose": "ဖိုင်ရွေးမည်",
    "upload.tooBig": "ကြီးလွန်းပါသည် (အများဆုံး 10 MB)။",
    "upload.badType": "ထောက်ပံ့ထားသော အမျိုးအစား မဟုတ်ပါ။ .csv, .json, သို့မဟုတ် .parquet သုံးပါ။",
    "upload.badParquet": "Parquet ဖိုင် ပုံစံ မဟုတ်ပါ (PAR1 အမှတ်အသား မရှိပါ)။",
    "upload.badCsv": "CSV အဖြစ် ဖတ်၍ မရပါ။",
    "upload.badJson": "JSON မမှန်ကန်ပါ။",
    "upload.embedTooBig": "လေ့လာမှု run ထဲတွင် ထည့်၍ ပို့နိုင်လောက်အောင် ကြီးလွန်းပါသည် (အများဆုံး 256 KB)။ Workspace ထဲတွင် သိမ်းထားပါသည်။ သေးသော ဖိုင်ကို သုံးပါ။",
    "upload.parquetNote":
      "Parquet ဖိုင်ကို သိမ်းထားပါသည်။ သို့သော် ဆာဗာက လေ့လာ၍ မရခဲ့ပါ (ဆာဗာ မရောက်နိုင်ခြင်း၊ သို့မဟုတ် ဖိုင် ဖတ်၍ မရခြင်း)။ ကော်လံနှင့် preview ရရန် dataset endpoint ရှိသော ဆာဗာ လိုအပ်ပါသည်။ CSV နှင့် JSON ကို browser ထဲတွင် လေ့လာနိုင်ပါသည်။",
    "chat.parquetNoCodegen":
      "Parquet dataset ကို ဤနေရာတွင် preview ကြည့်၍ ရပါသည်။ သို့သော် code ထုတ်ပေးရန် CSV သို့မဟုတ် JSON လိုအပ်ပါသည် — Python runtime တွင် Parquet reader မရှိပါ။",
    "upload.remove": "ဖယ်ရှားမည်",
    "upload.rows": "အတန်း",
    "upload.columns": "ကော်လံ",
    "chat.title": "ဒေတာအကြောင်း မေးပါ",
    "chat.placeholder": "ဥပမာ — ဒေသအလိုက် ရောင်းအားကို အကျဉ်းချုပ်ပြီး bar chart ပြပါ…",
    "chat.send": "ကုဒ် ရေးဆွဲမည်",
    "chat.attachHint": "ဦးစွာ dataset တွဲပါ — composer က ကော်လံများကို ဖတ်ပါသည်။",
    "chat.composerNote":
      "ဤသည်မှာ သင့်မေးခွန်းမှ ပြင်နိုင်သော Python ကုဒ်ကို template ဖြင့် ရေးဆွဲခြင်းဖြစ်သည်။ ဆာဗာတွင် AI agent endpoint မရှိသေးသဖြင့် run မလုပ်မီ ကုဒ်ကို စစ်ပါ။",
    "chat.activity": "လုပ်ဆောင်ချက်",
    "chat.noDataset": "ဦးစွာ dataset တင်ပါ၊ ပြီးမှ ၎င်းအကြောင်း မေးပါ။",
    "run.run": "လေ့လာမှု run မည်",
    "run.running": "Run နေသည်…",
    "run.stop": "ရပ်မည်",
    "run.retry": "ပြန်ကြိုးစားမည်",
    "run.rerun": "ပြန် run မည်",
    "run.cancelled": "ရပ်လိုက်ပြီ။",
    "run.codeLabel": "Python ကုဒ် (ပြင်နိုင်သည်)",
    "run.timeoutLabel": "အချိန်ကန့်သတ်ချက် (စက္ကန့်)",
    "run.editCodeHint": "Run မလုပ်မီ ကုဒ်ကို စစ်ပြီး ပြင်ပါ။ ယုံကြည်ရသော ကုဒ်ကိုသာ run ပါ — ဤသည်မှာ ယုံကြည်ရသော node MVP ဖြစ်ပြီး ရန်လိုသော ကုဒ်အတွက် sandbox မဟုတ်ပါ။",
    "console.title": "Console",
    "console.waiting": "လေ့လာမှု run လိုက်လျှင် output ကို ဤနေရာတွင် ပြပါမည်။",
    "console.liveNote": "တိုက်ရိုက် အခြေအနေ",
    "console.stdout": "stdout",
    "console.stderr": "stderr",
    "console.streamNote":
      "ဆာဗာ stream က job အခြေအနေကိုသာ ပို့ပြီး output အပိုင်းအစများကို မပို့ပါ။ ထို့ကြောင့် stdout/stderr ကို run ပြီးမှ ပြပါသည်။ Stream ပြတ်လျှင် app က polling ဖြင့် ဆက်လုပ်ပါသည်။",
    "results.title": "ရလဒ်များ",
    "results.empty": "ရလဒ် မရှိသေးပါ။",
    "results.table": "ဇယား",
    "results.download": "ဒေါင်းလုဒ်",
    "results.open": "ဖွင့်မည်",
    "results.draft": "မူကြမ်း — အပြီးမဟုတ်သေးပါ",
    "results.final": "အပြီးသတ် — အတည်ပြုပြီးပါပြီ",
    "results.finalHint": "အတည်ပြုမခံရမချင်း ရလဒ်များမှာ မူကြမ်းအဖြစ်သာ ရှိနေပါသည်။",
    "approval.title": "အတည်ပြုချက်များ",
    "approval.none": "စောင့်နေသော အတည်ပြုချက် မရှိပါ။",
    "approval.approve": "အတည်ပြုမည်",
    "approval.deny": "ငြင်းမည်",
    "approval.refresh": "ပြန်စစ်မည်",
    "approval.requestFinal": "ရလဒ်ကို အပြီးအဖြစ် သတ်မှတ်မည်",
    "approval.finalRequested": "အပြီးသတ်ရန် အတည်ပြုချက် တောင်းထားပါပြီ — အောက်တွင် အတည်ပြုပါ။",
    "approval.expires": "ကုန်ဆုံးချိန်",
    "history.title": "Run မှတ်တမ်း",
    "history.search": "id, ကုဒ်, သို့မဟုတ် အမှား ရှာပါ…",
    "history.filterAll": "အခြေအနေ အားလုံး",
    "history.empty": "Run မရှိသေးပါ။",
    "history.loadMore": "ပိုပြမည်",
    "history.delete": "ဖျက်မည်",
    "history.deleteConfirm": "ဤ execution ကို ဖျက်မလား။ ပြီးဆုံးပြီးသော job များကိုသာ ဖျက်၍ ရပါသည်။",
    "history.view": "ကြည့်မည်",
    "history.export": "မှတ်တမ်း export လုပ်မည် (JSON)",
    "usage.title": "အသုံးပြုမှုနှင့် quota",
    "usage.unavailable": "ဤအကောင့်အတွက် ဆာဗာ metrics များ မရနိုင်ပါ။",
    "usage.unavailableHint": "Metrics ကြည့်ရန် Operator role လိုပါသည်။ သင့်ကိုယ်ပိုင် မှတ်တမ်းကိုတော့ အောက်တွင် ပြထားပါသည်။",
    "usage.jobsTotal": "သိမ်းထားသော job များ",
    "usage.jobsByState": "အခြေအနေအလိုက် job များ",
    "usage.artifactsUp": "တင်ထားသော artifact များ",
    "usage.artifactsDown": "ဒေါင်းလုဒ်လုပ်ထားသော artifact များ",
    "usage.authFailures": "ငြင်းပယ်ခံရသော ဝင်ရောက်မှုများ",
    "usage.timeouts": "အချိန်ကုန်သွားသော run များ",
    "usage.queueDepth": "စောင့်နေသော job များ",
    "usage.inFlight": "Run နေသော job များ",
    "usage.defaultsNote": "ဆာဗာ မူလသတ်မှတ်ချက် — အကောင့်တစ်ခုလျှင် တစ်ပြိုင်နက် 4 run၊ အဖွဲ့အစည်းတစ်ခုလျှင် 10 run။ သင့်ကိုယ်ပိုင် မှတ်တမ်း အရေအတွက်ကို အောက်တွင် ပြထားပါသည်။",
    "data.title": "ကျွန်တော့်ဒေတာ — export နှင့် ဖျက်ခြင်း",
    "data.exportHistory": "မှတ်တမ်း export လုပ်မည်",
    "data.exportHint": "ဤအကောင့်မြင်နိုင်သော execution များကို JSON အဖြစ် ဒေါင်းလုဒ်လုပ်ပါသည်။",
    "data.deleteJob": "ဆာဗာပေါ်မှ ပြီးဆုံးပြီးသော job ကို History tab မှ ဖျက်ပါ။",
    "data.clearLocal": "Local workspace ကို ရှင်းပြီး ထွက်မည်",
    "data.clearLocalHint": "ဤ browser မှ တင်ထားသော ဖိုင်များနှင့် session အထောက်အထားကို ဖယ်ရှားပါသည်။ ဆာဗာပေါ်က ဘာကိုမှ မဖျက်ပါ။",
    "data.cleared": "Local ဒေတာ ရှင်းပြီးပါပြီ။",
    "error.invalid_request": "ထို request မမှန်ကန်ပါ။ ကုဒ်နှင့် ကန့်သတ်ချက်များကို စစ်ပြီး ပြန်ကြိုးစားပါ။",
    "error.unauthorized": "ဝင်ရောက်ထားခြင်း မရှိပါ၊ သို့မဟုတ် ဆာဗာက အထောက်အထားကို ငြင်းပယ်ပါသည်။ ပြန်ဝင်ပါ။",
    "error.forbidden": "ဤအကောင့်က ထိုလုပ်ဆောင်ချက်ကို လုပ်ခွင့် မရှိပါ။",
    "error.not_found": "ထို job, ဖိုင်, သို့မဟုတ် artifact ကို ရှာမတွေ့ပါ (သို့မဟုတ် တခြားအကောင့်၏ ဟာ ဖြစ်ပါသည်)။",
    "error.conflict": "ရှိနှင့်ပြီးသော အရာနှင့် ကွဲလွဲနေပါသည် — ဥပမာ တူညီသော idempotency key ကို တခြား request အတွက် သုံးထားခြင်း။",
    "error.rate_limited": "request များလွန်းပါသည်။ ခဏစောင့်ပြီး ပြန်ကြိုးစားပါ။",
    "error.quota_exceeded": "အကောင့် သို့မဟုတ် အဖွဲ့အစည်း quota ပြည့်နေပါသည်။ run တစ်ခု ပြီးအောင် စောင့်ပါ၊ သို့မဟုတ် operator ကို ကန့်သတ်ချက် တိုးပေးရန် တောင်းပါ။",
    "error.capacity": "ဆာဗာတွင် ယခု လွတ်နေသော run slot မရှိပါ။ ခဏနေ ပြန်ကြိုးစားပါ။",
    "error.timed_out": "run က အချိန်ကန့်သတ်ချက်ထက် ကြာသဖြင့် ရပ်လိုက်ရပါသည်။ ဒေတာကို သေးအောင်လုပ်ပါ သို့မဟုတ် အချိန်ကို ပိုပေးပါ။",
    "error.isolation_unavailable": "ဆာဗာက ဤ run အတွက် လုံခြုံသော သီးခြား ပတ်ဝန်းကျင်ကို မစတင်နိုင်သဖြင့် run ဖို့ ငြင်းလိုက်ပါသည်။ Operator ကို ဆက်သွယ်ပါ။",
    "error.runtime_failure": "ကုဒ် run ၍ မရပါ။ အောက်ပါ အမှားအသေးစိတ်ကို စစ်ပါ — import ပျောက်ခြင်း သို့မဟုတ် စာလုံးပေါင်း မှားခြင်း ဖြစ်တတ်ပါသည်။",
    "error.server_error": "ဆာဗာတွင် ပြဿနာ ရှိပြီး ဘာမှ run မထားပါ။",
    "error.network": "ဆာဗာသို့ ဆက်သွယ်၍ မရပါ။ ဆာဗာ run နေသလား၊ ဤ page ကို တူညီသော origin မှ serve လုပ်သလား စစ်ပါ။",
    "error.unknown": "မမျှော်လင့်သော အရာ ဖြစ်သွားပါသည်။",
    "common.retry": "ပြန်ကြိုးစားမည်",
    "common.close": "ပိတ်မည်",
    "common.details": "အသေးစိတ်",
    "common.loading": "တင်နေသည်…",
    "common.language": "ဘာသာစကား",
    "common.seconds": "စက္ကန့်",
    "common.bytes": "B",
    "common.rows": "အတန်း",
    "common.copy": "ကူးမည်",
    "common.copied": "ကူးပြီးပါပြီ",
  },
};

export class I18n {
  locale: Locale;

  constructor(locale: Locale) {
    this.locale = locale;
    this.applyDocumentLang();
  }

  setLocale(locale: Locale): void {
    this.locale = locale;
    saveLocale(locale);
    this.applyDocumentLang();
  }

  /** Keep <html lang> in sync so screen readers use the right voice. */
  private applyDocumentLang(): void {
    if (typeof document !== "undefined") {
      document.documentElement.lang = this.locale === "my" ? "my" : "en";
    }
  }

  t(id: MessageId): string {
    return MESSAGES[this.locale][id] ?? MESSAGES.en[id] ?? id;
  }

  /** Plain-language headline for an API error kind. */
  error(kind: string): string {
    const id = `error.${kind}` as MessageId;
    return MESSAGES[this.locale][id] ?? MESSAGES.en[id] ?? MESSAGES.en["error.unknown"];
  }
}
