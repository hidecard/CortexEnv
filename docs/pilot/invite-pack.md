# Pilot invite pack (Phase 32)

Checklist items 7–8 (TODO 343, 355). Drafts ready to send; Smith
selects the 5–10 trusted users and sends. **No pilot users exist
yet, no invitations have been sent, no feedback collected.**
Companions: `docs/pilot/onboarding.md`, `docs/pilot/notice.md`,
`docs/pilot/support.md`, `docs/pilot/roster.md`.

## Provisioning checklist (Smith, in order)

1. Fill `roster.csv` from `docs/pilot/roster.example.csv`
   (pilot_id, org, role) — names stay private, never committed.
2. `./scripts/provision-pilot-users.sh --roster roster.csv --out config/principals.json`
3. Hand each API key over a private channel only; delete handover
   notes after delivery. Never paste keys into group chats/repo.
4. Send the invite below + onboarding + notice links.
5. Record invitation dates (not names/keys) for TODO 343 evidence.
6. After real use: collect feedback (questions below) into
   `pilot-data/feedback.jsonl`, run `scripts/pilot-metrics.sh`,
   record the summary for TODO 355. Never invent satisfaction data.

## Invite message — English

> Subject: You're invited to the CortexEnv trusted pilot
>
> Hi <name>, I'm inviting a small group (5–10 people) to try
> CortexEnv, my sandboxed code-execution engine, before any public
> beta. You'll get a personal API key and web access to run Python
> (and more) in an isolated sandbox.
>
> Please read the onboarding and pilot notice first — especially
> what data is stored and the acceptable-use rules. Your key is
> personal: don't share it. Expect rough edges; that's what the
> pilot is for. Feedback (what worked, what broke, what's missing)
> is the most valuable thing you can give back.
>
> Access: <URL> · Your key: sent separately · Support: <channel>

## Invite message — Myanmar

> Subject: CortexEnv trusted pilot ဖိတ်ခေါ်ခြင်း
>
> မင်္ဂလာပါ <name>၊ CortexEnv (sandboxed code-execution engine) ကို
> public beta မထုတ်ခင် လူ ၅–၁၀ ယောက်နဲ့ အရင် စမ်းသုံးကြည့်ဖို့
> ဖိတ်ခေါ်ပါတယ်။ ကိုယ်ပိုင် API key နဲ့ web access ရပါမယ် —
> Python code တွေကို isolated sandbox ထဲမှာ run လို့ရပါတယ်။
>
> Onboarding နဲ့ pilot notice ကို အရင် ဖတ်ပေးပါ — data ဘာတွေ
> သိမ်းတယ်၊ acceptable-use စည်းကမ်းတွေ အထူးသဖြင့်။ Key က
> ကိုယ်ပိုင်ဖြစ်လို့ မမျှဝေပါနဲ့။ အဆင်မပြေတာတွေ ရှိနိုင်ပါတယ် —
> အဲဒါကြောင့်ပဲ pilot လုပ်တာပါ။ Feedback (အဆင်ပြေတာ၊ ပျက်တာ၊
> လိုနေတာ) က အတန်ဖိုးအရှိဆုံးပါ။
>
> Access: <URL> · Key: သီးခြား ပို့ပေးပါမယ် · Support: <channel>

## Feedback questions (after real use)

1. What did you run, and did it complete as expected? (1–5)
2. How fast did jobs feel? Any timeouts or queue waits?
3. Anything confusing in onboarding, the web UI, or errors?
4. Did anything fail that should have worked? Exact message?
5. What would you need before using this for real work?
6. Overall satisfaction (1–5) + one sentence why.
