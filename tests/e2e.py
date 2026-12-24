"""End-to-end test of the Postern API against a live mail server.

Works for both back ends. It signs in, sends real messages, reads them back,
moves, flags, searches and deletes them, and checks the security behaviour
(cross-site checks, cookie flags, sanitised HTML, response headers).

usage: e2e.py --base http://127.0.0.1:8080 --email U --password P
              [--smtp-log FILE] [--imap HOST:PORT:USER:PASS | --jmap URL] [--evil-subject S]
              [--admin http://127.0.0.1:8081 --binary PATH --data-dir DIR]
"""
import argparse, calendar, email.policy, imaplib, json, os, subprocess, sys, time
from email.message import EmailMessage
import requests

ap = argparse.ArgumentParser()
ap.add_argument("--base", required=True)
ap.add_argument("--email", required=True)
ap.add_argument("--password", required=True)
ap.add_argument("--smtp-log")
ap.add_argument("--imap")
ap.add_argument("--jmap", help="base URL of tests/jmap_mock.py, to store messages with a chosen date")
ap.add_argument("--evil-subject", default="Newsletter")
ap.add_argument("--admin")
ap.add_argument("--binary")
ap.add_argument("--data-dir")
ap.add_argument("--skip-rate-limit", action="store_true")
ap.add_argument("--any-domain", action="store_true", help="the server list uses the \"*\" domain: no address is refused up front")
ap.add_argument("--trash-name", help="use (and create) this folder as trash; for servers whose Trash is read-only")
A = ap.parse_args()
B = A.base
H = {"x-postern": "1"}
passed = []


def ok(name, cond, detail=""):
    if not cond:
        print(f"FAIL  {name}  {detail}")
        sys.exit(1)
    passed.append(name)
    print(f"ok    {name}")


EVIL = (
    "From: News <news@example.com>\r\nTo: {to}\r\nSubject: {subj}\r\n"
    "Message-ID: <evil1@example.com>\r\nMIME-Version: 1.0\r\n"
    'Content-Type: multipart/related; boundary="rel"\r\n\r\n'
    "--rel\r\nContent-Type: text/html; charset=utf-8\r\n\r\n"
    '<p>Hello <b>reader</b><script>window.pwned=1</script>'
    '<img src="https://tracker.example/p.gif"><img src="cid:logo1" onerror="window.pwned=2">'
    '<a href="javascript:window.pwned=3">x</a><form action="https://evil.example"><input name=p></form></p>\r\n'
    "--rel\r\nContent-Type: image/png\r\nContent-ID: <logo1>\r\nContent-Transfer-Encoding: base64\r\n\r\n"
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==\r\n"
    "--rel--\r\n"
)

s = requests.Session()

# ---- before sign-in ---------------------------------------------------------
r = s.get(f"{B}/api/config")
ok("public config", r.status_code == 200 and r.json()["configured"] is True)
ok("api needs a session", s.get(f"{B}/api/me").status_code == 401)
ok("mailboxes need a session", s.get(f"{B}/api/mailboxes").status_code == 401)
cred = {"email": A.email, "password": A.password}
ok("POST without custom header is refused", s.post(f"{B}/api/login", json=cred).status_code == 403)
ok("POST from another origin is refused",
   s.post(f"{B}/api/login", json=cred, headers={**H, "Origin": "https://evil.example"}).status_code == 403)
ok("POST marked cross-site is refused",
   s.post(f"{B}/api/login", json=cred, headers={**H, "Sec-Fetch-Site": "cross-site"}).status_code == 403)
r = s.post(f"{B}/api/login", json={"email": A.email, "password": "wrong-password"}, headers=H)
ok("wrong password", r.status_code == 401 and r.json()["error"] == "bad_credentials")
r = s.post(f"{B}/api/login", json={"email": "someone@not-configured.example", "password": "x"}, headers=H)
if A.any_domain:
    ok("any domain is passed to the server, which refuses it", r.status_code == 401 and r.json()["error"] == "bad_credentials")
else:
    ok("unknown domain", r.status_code == 403 and r.json()["error"] == "unknown_domain")
r = s.post(f"{B}/api/login", json={"email": "no-at-sign", "password": "x"}, headers=H)
ok("malformed address", r.status_code == 401)

r = s.get(f"{B}/")
ok("app shell served", r.status_code == 200 and "text/html" in r.headers["content-type"])
csp = r.headers.get("content-security-policy", "")
ok("app shell policy", "script-src 'self'" in csp and "unsafe-inline" not in csp and "frame-ancestors 'none'" in csp
   and "require-trusted-types-for 'script'" in csp, csp)
ok("app shell headers", r.headers.get("x-content-type-options") == "nosniff"
   and r.headers.get("referrer-policy") == "no-referrer" and r.headers.get("x-frame-options") == "DENY"
   and r.headers.get("cross-origin-opener-policy") == "same-origin")
ok("unknown path is 404", s.get(f"{B}/no/such/file.js").status_code == 404)
ok("health", s.get(f"{B}/healthz").text == "ok")

# ---- sign-in ----------------------------------------------------------------
r = s.post(f"{B}/api/login", json=cred, headers=H)
ok("sign-in", r.status_code == 200, r.text)
setc = r.headers.get("set-cookie", "")
ok("cookie flags", "HttpOnly" in setc and "SameSite=Strict" in setc and "Path=/" in setc, setc)
cookie_value = setc.split(";")[0].split("=", 1)[1]
ok("cookie hides credentials", A.password not in cookie_value and A.email.split("@")[0] not in cookie_value)
me = s.get(f"{B}/api/me").json()
ok("me", me["email"] == A.email.lower() and me["protocol"] in ("imap", "jmap"), str(me))
PROTO = me["protocol"]

tampered = cookie_value[:-3] + ("AAA" if not cookie_value.endswith("AAA") else "BBB")
name = setc.split("=", 1)[0]
ok("tampered cookie is refused", requests.get(f"{B}/api/me", cookies={name: tampered}).status_code == 401)


def boxes():
    r = s.get(f"{B}/api/mailboxes")
    assert r.status_code == 200, r.text
    return r.json()["mailboxes"]


def by_role(role):
    return next((m for m in boxes() if m["role"] == role), None)


def by_name(n):
    return next((m for m in boxes() if m["name"] == n), None)


def listing(mailbox, q=None, **extra):
    params = {"mailbox": mailbox, **extra}
    if q:
        params["q"] = q
    r = s.get(f"{B}/api/messages", params=params)
    assert r.status_code == 200, r.text
    return r.json()


def find(mailbox, subject, tries=30):
    for _ in range(tries):
        for m in listing(mailbox)["items"]:
            if m["subject"] == subject:
                return m
        time.sleep(0.2)
    return None


def send(meta, files=()):
    return s.post(f"{B}/api/send", headers=H,
                  files=[("meta", (None, json.dumps(meta), "application/json"))] +
                        [("file", f) for f in files])


inbox, sent, trash = by_role("inbox"), by_role("sent"), by_role("trash")
ok("special folders found", inbox and sent and trash, str(boxes()))
drafts = by_role("drafts")
if not drafts:
    r = s.post(f"{B}/api/mailboxes/create", json={"name": "Drafts"}, headers=H)
    ok("create Drafts", r.status_code == 200, r.text)
    drafts = by_role("drafts")
ok("drafts folder", drafts is not None)
if A.trash_name:
    if not by_name(A.trash_name):
        s.post(f"{B}/api/mailboxes/create", json={"name": A.trash_name}, headers=H)
    trash = by_name(A.trash_name)
IN, SENT, TRASH, DRAFTS = inbox["id"], sent["id"], trash["id"], drafts["id"]

page = listing(IN)
ok("inbox lists messages", page["total"] >= 1 and len(page["items"]) >= 1)
first = page["items"][0]
ok("summary fields", all(k in first for k in
                         ("id", "subject", "from", "date", "seen", "flagged", "preview", "attachment", "size")))
dates = [m["date"] for m in page["items"] if m["date"]]
ok("newest first", dates == sorted(dates, reverse=True), str(dates))

# ---- folders ----------------------------------------------------------------
FOLDER = "Prüfung – Tests"
for stale in (FOLDER, "Renamed äöü"):
    old = by_name(stale)
    if old:
        s.post(f"{B}/api/mailboxes/delete", json={"id": old["id"]}, headers=H)
r = s.post(f"{B}/api/mailboxes/create", json={"name": FOLDER}, headers=H)
ok("create folder with non-ASCII name", r.status_code == 200 and by_name(FOLDER) is not None, r.text)
r = s.post(f"{B}/api/mailboxes/create", json={"name": "bad\r\nname"}, headers=H)
ok("folder name with line break refused", r.status_code == 400)
r = s.post(f"{B}/api/mailboxes/rename", json={"id": by_name(FOLDER)["id"], "name": "Renamed äöü"}, headers=H)
ok("rename folder", r.status_code == 200 and by_name("Renamed äöü") and not by_name(FOLDER), r.text)
FID = by_name("Renamed äöü")["id"]

# ---- send and receive -------------------------------------------------------
token = f"tok{int(time.time() * 1000)}"
subject = f"Grüße {token} ☃"
blob = bytes(range(256)) * 40
if A.smtp_log and os.path.exists(A.smtp_log):
    os.remove(A.smtp_log)
r = send({"from_name": "Demo Üser", "to": f"Me Myself <{A.email}>", "cc": "copy@example.org",
          "bcc": "hidden@example.org", "subject": subject,
          "text": f"Hello,\n\nthis is the body {token}.\näöü\n", "sent_mailbox": SENT},
         files=[("data ü.bin", blob, "application/octet-stream")])
ok("send", r.status_code == 200 and r.json()["ok"], r.text)
if A.smtp_log:
    env = json.loads(open(A.smtp_log).read().strip().splitlines()[-1])
    ok("envelope has every recipient incl. bcc",
       sorted(env["rcpt"]) == sorted([A.email, "copy@example.org", "hidden@example.org"]), str(env))
    ok("envelope sender", env["from"] == A.email)
got = find(IN, subject)
ok("message arrives in the inbox", got is not None)
ok("arrives unread with attachment mark", got["seen"] is False and got["attachment"] is True, str(got))
ok("preview from body", token in got["preview"], got["preview"])
ok("sender name encoded and decoded", got["from"][0]["name"] == "Demo Üser", str(got["from"]))
v = s.get(f"{B}/api/message", params={"mailbox": IN, "id": got["id"]}).json()
ok("view text", f"this is the body {token}" in v["text"] and "äöü" in v["text"])
ok("view recipients", v["to"][0]["email"] == A.email and v["cc"][0]["email"] == "copy@example.org")
ok("received copy has no Bcc", v["bcc"] == [])
ok("view attachment", len(v["attachments"]) == 1 and v["attachments"][0]["name"] == "data ü.bin"
   and v["attachments"][0]["size"] == len(blob), str(v["attachments"]))
r = s.get(f"{B}/api/message/part", params={"mailbox": IN, "id": got["id"], "part": v["attachments"][0]["part"]})
ok("attachment bytes identical", r.content == blob)
ok("attachment is a download", r.headers["content-type"] == "application/octet-stream"
   and r.headers["content-disposition"].startswith("attachment")
   and r.headers.get("x-content-type-options") == "nosniff"
   and "sandbox" in r.headers.get("content-security-policy", ""), str(r.headers))
r = s.get(f"{B}/api/message/part", params={"mailbox": IN, "id": got["id"], "part": v["attachments"][0]["part"], "inline": 1})
ok("non-image is never served inline", r.headers["content-type"] == "application/octet-stream")
ok("unknown part", s.get(f"{B}/api/message/part", params={"mailbox": IN, "id": got["id"], "part": 0}).status_code == 404)
copy = find(SENT, subject)
ok("copy filed in Sent", copy is not None and copy["seen"] is True, str(copy))
cv = s.get(f"{B}/api/message", params={"mailbox": SENT, "id": copy["id"]}).json()
ok("Sent copy keeps Bcc", [a["email"] for a in cv["bcc"]] == ["hidden@example.org"], str(cv["bcc"]))
raw = s.get(f"{B}/api/message/raw", params={"mailbox": IN, "id": got["id"]})
ok("raw download", b"Subject:" in raw.content and raw.headers["content-disposition"].startswith("attachment")
   and b"hidden@example.org" not in raw.content)
rawv = s.get(f"{B}/api/message/raw", params={"mailbox": IN, "id": got["id"], "view": 1})
ok("raw view is plain text", rawv.headers["content-type"].startswith("text/plain")
   and rawv.headers.get("x-content-type-options") == "nosniff")

r = send({"to": "", "subject": "no recipients", "text": "x", "sent_mailbox": SENT})
ok("send without recipients refused", r.status_code == 400)
r = send({"to": "not an address", "subject": "x", "text": "x"})
ok("send to invalid address refused", r.status_code == 400)
r = requests.post(f"{B}/api/send", cookies=s.cookies, files=[("meta", (None, "{}", "application/json"))])
ok("send without custom header refused", r.status_code == 403)

# ---- reply ------------------------------------------------------------------
rsubj = f"Re: {subject}"
r = send({"to": A.email, "subject": rsubj, "text": "reply body", "sent_mailbox": SENT,
          "in_reply_to": v["message_id"], "references": v["references"] + [v["message_id"]],
          "answered": {"mailbox": IN, "id": got["id"]}})
ok("send reply", r.status_code == 200, r.text)
reply = find(IN, rsubj)
ok("reply arrives", reply is not None)
rv = s.get(f"{B}/api/message", params={"mailbox": IN, "id": reply["id"]}).json()
ok("reply references the original", v["message_id"] in rv["references"], str(rv["references"]))
again = next(m for m in listing(IN)["items"] if m["id"] == got["id"])
ok("original flagged as answered", again["answered"] is True)

# ---- forward with the original attachment -----------------------------------
fsubj = f"Fwd: {subject}"
r = send({"to": A.email, "subject": fsubj, "text": "see attachment", "sent_mailbox": SENT,
          "forward": {"mailbox": IN, "id": got["id"], "parts": [v["attachments"][0]["part"]]}})
ok("forward", r.status_code == 200, r.text)
fw = find(IN, fsubj)
fv = s.get(f"{B}/api/message", params={"mailbox": IN, "id": fw["id"]}).json()
ok("forward carries the attachment", len(fv["attachments"]) == 1 and fv["attachments"][0]["size"] == len(blob))

# ---- flags ------------------------------------------------------------------
def flag(mailbox, ids, name, on):
    return s.post(f"{B}/api/flags", json={"mailbox": mailbox, "ids": ids, "flag": name, "on": on}, headers=H)


def row(mailbox, mid):
    return next((m for m in listing(mailbox)["items"] if m["id"] == mid), None)


unread_before = by_role("inbox")["unread"]
ok("mark read", flag(IN, [got["id"]], "seen", True).status_code == 200 and row(IN, got["id"])["seen"] is True)
ok("unread count drops", by_role("inbox")["unread"] == unread_before - 1)
ok("mark unread", flag(IN, [got["id"]], "seen", False).status_code == 200 and row(IN, got["id"])["seen"] is False)
ok("star", flag(IN, [got["id"]], "flagged", True).status_code == 200 and row(IN, got["id"])["flagged"] is True)
ok("unstar", flag(IN, [got["id"]], "flagged", False).status_code == 200 and row(IN, got["id"])["flagged"] is False)
ok("unknown flag refused", flag(IN, [got["id"]], "deleted", True).status_code == 400)
ok("empty id list refused", flag(IN, [], "seen", True).status_code == 400)
bad_ids = ["1:*", "1 OR 2", "1\r\nA1 LOGOUT", "../x", "a/b"]
ok("malformed ids refused", all(flag(IN, [b], "seen", True).status_code == 400 for b in bad_ids))
ok("malformed folder refused", flag("IN\r\nBOX", [got["id"]], "seen", True).status_code == 400)

# ---- search -----------------------------------------------------------------
res = listing(IN, q=token)
ok("search finds by body or subject", res["total"] >= 1 and any(m["id"] == got["id"] for m in res["items"]), str(res["total"]))
ok("search with no match", listing(IN, q="zzz-no-such-text-zzz")["total"] == 0)
ok("search survives quotes and umlauts", s.get(f"{B}/api/messages", params={"mailbox": IN, "q": 'a"b\\c ü'}).status_code == 200)

# ---- search operators, sorting, paging, all folders -------------------------
def store(box, raw, received, flags=()):
    """Puts a message into a folder behind the gateway's back, with a received date of our choosing."""
    if A.imap:
        host, port, user, pw = A.imap.split(":")
        im = imaplib.IMAP4(host, int(port))
        im.login(user, pw)
        typ, data = im.append('"%s"' % box["id"], " ".join("\\" + f for f in flags),
                              imaplib.Time2Internaldate(received), raw)
        im.logout()
        assert typ == "OK", data
        return
    auth = (A.email, A.password)
    up = requests.post(f"{A.jmap}/jmap/upload/acc1/", data=raw, auth=auth).json()
    item = {"blobId": up["blobId"], "mailboxIds": {box["id"]: True},
            "keywords": {"$" + f.lower(): True for f in flags},
            "receivedAt": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(received))}
    r = requests.post(f"{A.jmap}/jmap/api/", auth=auth, json={
        "using": ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:mail"],
        "methodCalls": [["Email/import", {"accountId": "acc1", "emails": {"m": item}}, "0"]]}).json()
    assert "m" in r["methodResponses"][0][1].get("created", {}), r


def make(frm, to, subj, text, attach=None):
    m = EmailMessage(policy=email.policy.SMTP)
    m["From"], m["To"], m["Subject"] = frm, to, subj
    m["Date"] = "Wed, 01 Jan 2020 12:00:00 +0000"  # the same for all: lists go by the received date
    m.set_content(text)
    if attach:
        m.add_attachment(attach, maintype="application", subtype="octet-stream", filename="a.bin")
    return m.as_bytes()


if not (A.imap or A.jmap):
    print("note  search and sorting details not checked: they need --imap or --jmap")
else:
    st = f"srt{int(time.time() * 1000)}"
    SFOLDER = f"Sorted {st}"
    r = s.post(f"{B}/api/mailboxes/create", json={"name": SFOLDER}, headers=H)
    ok("create folder for sorting", r.status_code == 200, r.text)
    sbox = by_name(SFOLDER)
    SID = sbox["id"]
    inbox_before = listing(IN)["total"]

    def noon(y, m, d):
        return calendar.timegm((y, m, d, 12, 0, 0))

    # Stored in this order. Received dates, subjects, senders, recipients and
    # sizes each give a different order, and the oldest message comes last.
    # The senders' addresses run against their names on purpose.
    A_ME, PAD = "demo@example.com", "padding line of the message\r\n"
    STORED = [
        ("cherry", make("Jörg Jansen <a1@example.net>", f"Uwe <{A_ME}>", f"Cherry {st}",
                        f"{st}\r\nquartz sits here, and far from it: marble.\r\n" + PAD * 20),
         noon(2023, 5, 10), ("Seen",)),
        ("gruesse", make("Anna Adler <z9@example.net>", f"Willi <{A_ME}>", f"Grüße aus München {st}",
                         f"{st}\r\nSchöne Fußgängerzone, quartz only.\r\n" + PAD * 40),
         noon(2025, 2, 20), ("Seen", "Flagged")),
        ("banana", make("dora@example.net", f"Tina <{A_ME}>", f"Re: Banana {st}",
                        f"{st}\r\nquartz marble side by side, ref:12345\r\n" + PAD * 1500),
         noon(2024, 8, 15), ()),
        ("elder", make("Zoe Zander <b2@example.net>", f"Xaver <{A_ME}>", f"Elderberry {st}",
                       f"{st}\r\nneither stone\r\n", attach=bytes(range(256)) * 20),
         noon(2022, 11, 5), ()),
        ("apple", make("Anna Adler <z9@example.net>", f"Vera <{A_ME}>", f"apple {st}",
                       f"{st}\r\nmarble only\r\n"),
         noon(2019, 3, 1), ("Flagged",)),
    ]
    for _, raw_msg, when, flags in STORED:
        store(inbox, raw_msg, when, flags)
    KEYS = {"Cherry": "cherry", "Grüße": "gruesse", "Re: Banana": "banana", "Elderberry": "elder", "apple": "apple",
            "Filed": "filed", "Older": "older"}

    def keys(page):
        return [next(k for p, k in KEYS.items() if m["subject"].startswith(p)) for m in page["items"]]

    def hits(q, **extra):
        page = listing(IN, q=f"{st} {q}".strip(), **extra)
        assert page["total"] == len(page["items"]), str(page)
        return keys(page)

    def expect(name, q, *want):
        got_keys = hits(q)
        ok(name, sorted(got_keys) == sorted(want), f"{q!r}: {got_keys}")

    NEWEST = ["gruesse", "banana", "cherry", "elder", "apple"]

    # words, phrases, exclusion
    expect("search: every word must match, adjacent or not", "marble quartz", "cherry", "banana")
    expect("search: quoted phrase", '"quartz marble"', "banana")
    expect("search: phrase in a field", 'subject:"aus München"', "gruesse")
    expect("search: phrase keeps its word order", '"marble quartz"')
    expect("search: excluded word", "-quartz", "elder", "apple")
    expect("search: excluded operator", "-from:anna quartz", "cherry", "banana")
    # fields
    expect("search: from: by name", "from:anna", "gruesse", "apple")
    expect("search: from: by address", "from:dora@example.net", "banana")
    expect("search: to:", "to:xaver", "elder")
    expect("search: subject:", "subject:cherry", "cherry")
    expect("search: subject: does not look in the text", "subject:quartz")
    expect("search: body:", "body:neither", "elder")
    # That body: leaves the subject out is not checked: pymap's BODY key looks in the headers too.
    # marks
    expect("search: is:unread", "is:unread", "banana", "elder", "apple")
    expect("search: is:read", "is:read", "cherry", "gruesse")
    expect("search: is:starred", "is:starred", "gruesse", "apple")
    expect("search: is:unstarred", "is:unstarred", "cherry", "banana", "elder")
    expect("search: operators combine", "is:starred is:unread", "apple")
    cid = next(m["id"] for m in listing(IN, q=st)["items"] if m["subject"].startswith("Cherry"))
    s.post(f"{B}/api/flags", json={"mailbox": IN, "ids": [cid], "flag": "flagged", "on": True}, headers=H)
    expect("search: is:starred follows a new star at once", "is:starred", "gruesse", "apple", "cherry")
    # attachment, dates, sizes
    expect("search: has:attachment", "has:attachment", "elder")
    expect("search: -has:attachment", "-has:attachment", "cherry", "gruesse", "banana", "apple")
    expect("search: before:", "before:2023-01-01", "elder", "apple")
    expect("search: before: leaves the day itself out", "before:2022-11-05", "apple")
    expect("search: after: includes the day itself", "after:2024-08-15", "gruesse", "banana")
    expect("search: date range", "after:2022-01-01 before:2024-01-01", "cherry", "elder")
    expect("search: on:", "on:2023-05-10", "cherry")
    expect("search: -on: leaves only that day out", "-on:2023-05-10", "gruesse", "banana", "elder", "apple")
    expect("search: an age beyond the calendar is still a valid search", "older_than:3000y")
    expect("search: a size beyond 32 bits is still a valid search", "larger:900g")
    expect("search: older_than:", "older_than:1d", *NEWEST)
    expect("search: newer_than:", "newer_than:1d")
    expect("search: larger:", "larger:20k", "banana")
    expect("search: smaller:", "smaller:20k", "cherry", "gruesse", "elder", "apple")
    # non-ASCII text, and text that only looks like an operator
    expect("search: umlauts in the subject", "Grüße", "gruesse")
    expect("search: umlauts with subject:", "subject:München", "gruesse")
    expect("search: two non-ASCII words", "Grüße München", "gruesse")
    expect("search: umlauts in the text", "Fußgängerzone", "gruesse")
    expect("search: umlauts in the sender's name", "from:Jörg", "cherry")
    expect("search: excluded non-ASCII word", "-München is:starred", "apple", "cherry")
    expect("search: unknown operator is plain text", "ref:12345", "banana")

    # sorting
    p0 = listing(IN, q=st)
    ok("sort: newest received first, whatever was stored last", keys(p0) == NEWEST, str(keys(p0)))
    ok("sort: the default order is reported", p0["sort"] == "date" and p0["descending"] is True, str(p0)[:200])

    def order_is(name, want, reported, **params):
        page = listing(IN, q=st, **params)
        ok(name, keys(page) == want and (page["sort"], page["descending"]) == reported,
           f"{keys(page)} {page['sort']} {page['descending']}")

    order_is("sort: oldest first", NEWEST[::-1], ("date", False), order="asc")
    order_is("sort: date descending when asked", NEWEST, ("date", True), sort="date", order="desc")
    order_is("sort: subject, ignoring case and Re:", ["apple", "banana", "cherry", "elder", "gruesse"],
             ("subject", False), sort="subject")
    order_is("sort: subject from Z", ["gruesse", "elder", "cherry", "banana", "apple"],
             ("subject", True), sort="subject", order="desc")
    # Anna wrote two of them: the newer one comes first in either direction.
    order_is("sort: sender by name, equal ones newest first", ["gruesse", "apple", "banana", "cherry", "elder"],
             ("from", False), sort="from")
    order_is("sort: sender from Z, equal ones newest first", ["elder", "cherry", "banana", "gruesse", "apple"],
             ("from", True), sort="from", order="desc")
    order_is("sort: recipient", ["banana", "cherry", "apple", "gruesse", "elder"], ("to", False), sort="to")
    order_is("sort: largest first", ["banana", "elder", "gruesse", "cherry", "apple"], ("size", True), sort="size")
    order_is("sort: smallest first", ["apple", "cherry", "gruesse", "elder", "banana"],
             ("size", False), sort="size", order="asc")
    for bad in ({"sort": "bogus"}, {"order": "bogus"}):
        ok(f"unknown {next(iter(bad))} refused",
           s.get(f"{B}/api/messages", params={"mailbox": IN, **bad}).status_code == 400)

    # paging
    def pages_agree(name, count, **params):
        full = [(m.get("mailbox"), m["id"]) for m in listing(IN, q=st, **params)["items"]]
        parts = [listing(IN, q=st, limit=2, offset=o, **params) for o in range(0, count, 2)]
        joined = [(m.get("mailbox"), m["id"]) for p in parts for m in p["items"]]
        ok(name, len(full) == count and joined == full and len(set(joined)) == count
           and all(p["total"] == count and p["offset"] == i * 2 for i, p in enumerate(parts)), f"{full} {joined}")

    pages_agree("paging: pages join up", 5)
    pages_agree("paging: pages join up when sorted by sender", 5, sort="from")
    past = listing(IN, q=st, limit=2, offset=10)
    ok("paging: past the end is empty", past["items"] == [] and past["total"] == 5, str(past))

    # a folder of its own, listed without a search
    store(sbox, make("Filed <f@example.net>", A_ME, f"Filed {st}", f"{st}\r\nfiledword\r\n"), noon(2024, 1, 2))
    store(sbox, make("Older <o@example.net>", A_ME, f"Older {st}", f"{st}\r\n"), noon(2018, 1, 2))
    ok("sort: folder without a search is newest first", keys(listing(SID)) == ["filed", "older"], str(listing(SID)))
    ok("sort: folder without a search, oldest first", keys(listing(SID, order="asc")) == ["older", "filed"])
    store(sbox, make("Banana <b@example.net>", A_ME, f"apple {st}", f"{st}\r\n"), noon(2021, 1, 2))
    ok("sort: a new arrival shows up in its place", keys(listing(SID)) == ["filed", "apple", "older"],
       str(keys(listing(SID))))

    # every folder at once
    ok("one folder: mail elsewhere is not found", listing(IN, q="filedword")["total"] == 0)
    everywhere = listing(IN, q=f"{st} filedword", scope="all")
    ok("all folders: mail elsewhere is found", keys(everywhere) == ["filed"] and everywhere["total"] == 1, str(everywhere))
    hit = everywhere["items"][0]
    ok("all folders: the hit names its folder", hit["mailbox"] == SID, str(hit))
    r = s.get(f"{B}/api/message", params={"mailbox": hit["mailbox"], "id": hit["id"]})
    ok("all folders: the hit can be opened", r.status_code == 200 and "filedword" in r.json()["text"], r.text[:200])
    p1 = listing(IN, q=st, scope="all")
    ok("all folders: one order across folders",
       keys(p1) == ["gruesse", "banana", "filed", "cherry", "elder", "apple", "apple", "older"], str(keys(p1)))
    ok("all folders: each item names the right folder",
       [m["mailbox"] == SID for m in p1["items"]] == [False, False, True, False, False, True, False, True]
       and all(m["mailbox"] in (IN, SID) for m in p1["items"]), str([m["mailbox"] for m in p1["items"]]))
    ok("all folders: umlauts", keys(listing(IN, q=f"{st} München", scope="all")) == ["gruesse"])
    pages_agree("all folders: pages join up", 8, scope="all")
    ok("one folder: items carry no folder", all("mailbox" not in m for m in p0["items"]))
    plain = listing(SID, scope="all")
    ok("all folders without a search is just the folder",
       plain["total"] == 3 and all("mailbox" not in m for m in plain["items"]), str(plain))

    # Leave everything as it was: later checks count messages.
    s.post(f"{B}/api/delete", json={"mailbox": IN, "ids": [m["id"] for m in listing(IN, q=st)["items"]]}, headers=H)
    r = s.post(f"{B}/api/mailboxes/delete", json={"id": SID}, headers=H)
    ok("sorting: cleaned up", r.status_code == 200 and by_name(SFOLDER) is None
       and listing(IN)["total"] == inbox_before and listing(IN, q=st, scope="all")["total"] == 0, r.text)

# ---- hostile HTML -----------------------------------------------------------
if A.imap:
    host, port, user, pw = A.imap.split(":")
    im = imaplib.IMAP4(host, int(port))
    im.login(user, pw)
    im.append("INBOX", "", imaplib.Time2Internaldate(time.time()),
              EVIL.format(to=A.email, subj=A.evil_subject).encode())
    im.logout()
evil = find(IN, A.evil_subject)
ok("hostile message present", evil is not None)
ev = s.get(f"{B}/api/message", params={"mailbox": IN, "id": evil["id"]}).json()
ok("hostile message flagged as HTML with remote images", ev["has_html"] and ev["remote_images"] and ev["can_load_images"])
h0 = s.get(f"{B}/api/message/html", params={"mailbox": IN, "id": evil["id"]})
low = h0.text.lower()
ok("HTML body is cleaned", "<b>reader</b>" in low and all(x not in low for x in
   ("<script", "pwned", "onerror", "javascript:", "<form", "<input", "tracker.example")), low[-600:])
c0 = h0.headers["content-security-policy"]
ok("frame policy: no script, no remote", "default-src 'none'" in c0 and "script-src" not in c0
   and "img-src 'self' data:;" in c0 and "sandbox allow-same-origin" in c0 and "allow-scripts" not in c0
   and "frame-ancestors 'self'" in c0, c0)
h1 = s.get(f"{B}/api/message/html", params={"mailbox": IN, "id": evil["id"], "images": 1})
ok("images load only on request", "tracker.example/p.gif" in h1.text and "https:" in h1.headers["content-security-policy"]
   and "<script" not in h1.text.lower())
if A.imap:
    ok("inline image rewritten", "/api/message/cid?" in h0.text, h0.text[-500:])
    r = s.get(f"{B}/api/message/cid", params={"mailbox": IN, "id": evil["id"], "cid": "logo1"})
    ok("inline image served as sniffed PNG", r.status_code == 200 and r.headers["content-type"] == "image/png"
       and r.content.startswith(b"\x89PNG"))
    ok("unknown content id", s.get(f"{B}/api/message/cid", params={"mailbox": IN, "id": evil["id"], "cid": "nope"}).status_code == 404)

# ---- move, trash, destroy ---------------------------------------------------
def post(path, body):
    return s.post(f"{B}{path}", json=body, headers=H)


r = post("/api/move", {"mailbox": IN, "ids": [reply["id"]], "dest": FID})
ok("move to folder", r.status_code == 200 and find(IN, rsubj, tries=1) is None and find(FID, rsubj) is not None, r.text)
ok("move to same folder refused", post("/api/move", {"mailbox": IN, "ids": [got["id"]], "dest": IN}).status_code == 400)
r = post("/api/delete", {"mailbox": IN, "ids": [fw["id"]], "trash": TRASH})
ok("delete moves to trash", r.status_code == 200 and r.json()["permanent"] is False
   and find(IN, fsubj, tries=1) is None and find(TRASH, fsubj) is not None)
in_trash = find(TRASH, fsubj)
r = post("/api/delete", {"mailbox": TRASH, "ids": [in_trash["id"]], "trash": TRASH})
ok("delete inside trash is permanent", r.status_code == 200 and r.json()["permanent"] is True
   and find(TRASH, fsubj, tries=1) is None)

# ---- drafts -----------------------------------------------------------------
dsubj = f"Draft {token}"
r = send({"to": "later@example.org", "subject": dsubj, "text": "v1", "draft": True, "drafts_mailbox": DRAFTS})
ok("save draft", r.status_code == 200 and r.json()["draft"] is True, r.text)
d1 = find(DRAFTS, dsubj)
ok("draft stored with draft flag", d1 is not None and d1["draft"] is True, str(d1))
r = send({"to": "later@example.org", "subject": dsubj, "text": "v2", "draft": True, "drafts_mailbox": DRAFTS,
          "replace_draft": {"mailbox": DRAFTS, "id": d1["id"]}})
time.sleep(0.3)
ds = [m for m in listing(DRAFTS)["items"] if m["subject"] == dsubj]
ok("saving again replaces the draft", r.status_code == 200 and len(ds) == 1 and ds[0]["id"] != d1["id"], str(ds))
dv = s.get(f"{B}/api/message", params={"mailbox": DRAFTS, "id": ds[0]["id"]}).json()
ok("draft has the new text", dv["text"].strip() == "v2")
ok("nothing was sent for drafts", find(IN, dsubj, tries=2) is None)
post("/api/delete", {"mailbox": DRAFTS, "ids": [ds[0]["id"]]})

# ---- clean up and folder delete ----------------------------------------------
r = post("/api/mailboxes/delete", {"id": FID})
ok("delete folder", r.status_code == 200 and by_name("Renamed äöü") is None, r.text)
if PROTO == "imap":
    ok("inbox cannot be deleted", post("/api/mailboxes/delete", {"id": IN}).status_code == 400)
leftovers = [m["id"] for m in listing(IN)["items"] if token in m["subject"]] + [evil["id"]]
post("/api/delete", {"mailbox": IN, "ids": leftovers})
leftovers = [m["id"] for m in listing(SENT)["items"] if token in m["subject"]]
if leftovers:
    post("/api/delete", {"mailbox": SENT, "ids": leftovers})
ok("cleanup", not any(token in m["subject"] for m in listing(IN)["items"]))

# ---- sign-out ---------------------------------------------------------------
old = dict(s.cookies)
r = s.post(f"{B}/api/logout", headers=H)
ok("sign-out clears the cookie", r.status_code == 200 and "Max-Age=0" in r.headers.get("set-cookie", ""))
ok("session gone", s.get(f"{B}/api/me").status_code == 401)
ok("old cookie cannot be replayed", requests.get(f"{B}/api/me", cookies=old).status_code == 401)

# ---- admin console ----------------------------------------------------------
if A.admin:
    a = requests.Session()
    ok("admin api needs sign-in", a.get(f"{A.admin}/api/state").status_code == 401)
    ok("admin page served", a.get(f"{A.admin}/").status_code == 200)
    r = a.get(f"{A.admin}/login", params={"token": "0" * 48}, allow_redirects=False)
    ok("admin: wrong token refused", r.status_code in (302, 303) and "denied" in r.headers["location"]
       and "set-cookie" not in r.headers)
    env2 = dict(os.environ, POSTERN_DATA_DIR=A.data_dir, POSTERN_ADMIN_URL=A.admin)
    link = subprocess.run([A.binary, "admin-link"], env=env2, capture_output=True, text=True).stdout.splitlines()[0]
    r = a.get(link, allow_redirects=False)
    ok("admin: link signs in", r.status_code in (302, 303) and "postern_admin=" in r.headers.get("set-cookie", ""), str(r.headers))
    ok("admin: link works once", "denied" in requests.get(link, allow_redirects=False).headers["location"])
    st = a.get(f"{A.admin}/api/state")
    ok("admin state", st.status_code == 200 and len(st.json()["servers"]) >= 1)
    servers = st.json()["servers"]
    ok("admin: save needs custom header", a.post(f"{A.admin}/api/servers", json={"servers": servers}).status_code == 403)
    bad = [dict(servers[0], id="has space")]
    ok("admin: invalid config refused", a.post(f"{A.admin}/api/servers", json={"servers": bad}, headers=H).status_code == 400)
    extra = servers + [{"id": "extra", "domains": ["extra.example"], "protocol": "jmap", "jmap_url": "https://jmap.extra.example"}]
    r = a.post(f"{A.admin}/api/servers", json={"servers": extra}, headers=H)
    ok("admin: save", r.status_code == 200, r.text)
    ok("admin: file written", 'id = "extra"' in open(os.path.join(A.data_dir, "servers.toml")).read())
    r = requests.post(f"{B}/api/login", json={"email": "x@extra.example", "password": "x"}, headers=H)
    ok("new domain is live without restart", r.status_code != 403, r.text)
    r = a.post(f"{A.admin}/api/servers", json={"servers": servers}, headers=H)
    ok("admin: restore", r.status_code == 200)
    t = a.post(f"{A.admin}/api/test", json=servers[0], headers=H)
    ok("admin: connection test", t.status_code == 200 and all(c["ok"] for c in t.json()["checks"]), t.text)
    ok("admin not reachable through the public port", requests.get(f"{B}/api/state").status_code == 404)

# ---- rate limit (last: it locks this address out for a while) ----------------
if not A.skip_rate_limit:
    codes = [requests.post(f"{B}/api/login", json={"email": A.email, "password": "wrong"}, headers=H).status_code
             for _ in range(12)]
    ok("repeated failures are rate limited", codes[-1] == 429 and 401 in codes, str(codes))
    ok("limit also holds for the right password", requests.post(f"{B}/api/login", json=cred, headers=H).status_code == 429)

print(f"\nALL {len(passed)} CHECKS PASSED ({PROTO})")
