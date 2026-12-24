// The three panes: folder rail, message list, reader.

import { useEffect, useRef, useState } from "preact/hooks";
import { language, t } from "./i18n";
import type { Key } from "./i18n";
import * as S from "./state";
import { Avatar, Icon, IconButton, Menu, MenuDivider, MenuItem, MenuLabel, Resizer, Spinner } from "./ui";

const ROLE_ICON: Record<string, string> = { inbox: "inbox", drafts: "drafts", sent: "sent", archive: "archive", junk: "junk", trash: "trash" };

function FolderRow({ box, depth = 0 }: { box: S.Mailbox; depth?: number }) {
  const active = S.current.value === box.id;
  const custom = !box.role;
  return (
    <div class={`folder ${active ? "active" : ""} ${box.selectable ? "" : "disabled"}`} style={{ paddingLeft: `${10 + depth * 16}px` }}>
      <button type="button" class="folder-main" disabled={!box.selectable} onClick={() => void S.selectMailbox(box.id)} aria-current={active ? "page" : undefined}>
        <Icon name={ROLE_ICON[box.role || ""] || "folder"} size={17} />
        <span class="folder-name">{S.displayName(box)}</span>
        {box.unread > 0 && <span class="badge">{box.unread > 999 ? "999+" : box.unread}</span>}
      </button>
      {custom && (
        <Menu icon="more" label={t("more")}>
          {(close) => (
            <>
              <MenuItem
                icon="pencil"
                label={t("rename")}
                onClick={() => {
                  close();
                  S.dialog.value = { kind: "folder", rename: box };
                }}
              />
              <MenuItem
                icon="trash"
                label={t("delete")}
                danger
                onClick={() => {
                  close();
                  S.dialog.value = { kind: "deleteFolder", box };
                }}
              />
            </>
          )}
        </Menu>
      )}
    </div>
  );
}

export function Rail() {
  const me = S.me.value!;
  return (
    <nav class={`rail ${S.railOpen.value ? "open" : ""}`} aria-label={t("folders")}>
      <div class="brand">
        <span class="logo" aria-hidden="true">
          <Icon name="mail" size={18} />
        </span>
        <span class="brand-name">{S.brand.value}</span>
      </div>
      <button type="button" class="primary compose-btn" onClick={() => S.newMessage()}>
        <Icon name="pencil" size={17} />
        {t("compose")}
      </button>
      <div class="folders">
        {S.specialBoxes.value.map((b) => (
          <FolderRow key={b.id} box={b} />
        ))}
        <div class="section">
          <span>{t("folders")}</span>
          <IconButton icon="plus" label={t("newFolder")} onClick={() => (S.dialog.value = { kind: "folder" })} />
        </div>
        {S.otherBoxes.value.map(({ box, depth }) => (
          <FolderRow key={box.id} box={box} depth={depth} />
        ))}
      </div>
      <div class="rail-foot">
        <div class="who" title={me.email}>
          <Avatar name={S.prefs.value.name} email={me.email} size={30} />
          <span class="who-mail">{me.email}</span>
        </div>
        <IconButton icon="settings" label={t("settings")} onClick={() => (S.dialog.value = { kind: "settings" })} />
        <IconButton icon="logout" label={t("signOut")} onClick={() => S.logout()} />
      </div>
      <Resizer which="rail" label={t("resizeRail")} />
    </nav>
  );
}

function MoveMenu({ ids, icon = "move" }: { ids: () => string[]; icon?: string }) {
  const targets = [...S.specialBoxes.value, ...S.otherBoxes.value.map((x) => x.box)].filter(
    (b) => b.selectable && (b.id !== S.current.value || S.searchScope.value === "all") && b.role !== "drafts" && b.role !== "sent",
  );
  return (
    <Menu icon={icon} label={t("moveTo")}>
      {(close) =>
        targets.map((b) => (
          <MenuItem
            key={b.id}
            icon={ROLE_ICON[b.role || ""] || "folder"}
            label={S.displayName(b)}
            onClick={() => {
              close();
              void S.moveTo(ids(), b);
            }}
          />
        ))
      }
    </Menu>
  );
}

/** Text with the words of the search marked. */
function Marked({ text, re }: { text: string; re: RegExp | null }) {
  if (!re || !text) return <>{text}</>;
  return (
    <>
      {text.split(re).map((part, i) => (i % 2 ? <mark>{part}</mark> : part))}
    </>
  );
}

function Row({ m, re, showFolder, showSize }: { m: S.Summary; re: RegExp | null; showFolder: boolean; showSize: boolean }) {
  const box = S.boxById(m.mailbox);
  const sentLike = ["sent", "drafts"].includes(box?.role || "");
  const people = sentLike ? S.who(m.to, "—") : S.who(m.from, "—");
  const isOpen = S.openId.value === m.key;
  const isSel = S.selected.value.has(m.key);
  return (
    <li class={`row ${m.seen ? "" : "unread"} ${isOpen ? "open" : ""} ${isSel ? "sel" : ""}`}>
      <label class="check" title={t("nSelected", S.selected.value.size + (isSel ? 0 : 1))}>
        <input type="checkbox" checked={isSel} onChange={() => S.toggleSelect(m.key)} />
        <span class="dot" />
      </label>
      <button type="button" class="row-main" onClick={() => void S.openMessage(m.key)}>
        <span class="row-top">
          <span class="row-from">
            <Marked text={people} re={re} />
          </span>
          <span class="row-marks">
            {m.security === "encrypted" && (
              <span title={t("encryptedMark")}>
                <Icon name="lock" size={13} />
              </span>
            )}
            {m.security === "signed" && (
              <span title={t("signedMark")}>
                <Icon name="seal" size={13} />
              </span>
            )}
            {m.answered && <Icon name="reply" size={13} />}
            {m.attachment && <Icon name="clip" size={13} />}
          </span>
          {showSize && <span class="row-size">{S.fmtSize(m.size)}</span>}
          <time class="row-date" dateTime={m.date || undefined}>{S.fmtDateShort(m.date)}</time>
        </span>
        <span class="row-subject">
          {showFolder && box && <span class="row-folder">{S.displayName(box)}</span>}
          <Marked text={m.subject || t("noSubject")} re={re} />
        </span>
        <span class={`row-preview ${m.security === "encrypted" && !m.preview ? "muted-preview" : ""}`}>
          {m.security === "encrypted" && !m.preview ? t("encryptedPreview") : <Marked text={m.preview} re={re} />}
        </span>
      </button>
      <button
        type="button"
        class={`row-star ${m.flagged ? "on" : ""}`}
        title={m.flagged ? t("unstar") : t("star")}
        aria-label={m.flagged ? t("unstar") : t("star")}
        aria-pressed={m.flagged}
        onClick={() => void S.setFlag([m.key], "flagged", !m.flagged)}
      >
        <Icon name="star" size={15} fill={m.flagged} />
      </button>
    </li>
  );
}

/** The refresh button turns while the request runs, and always finishes its turn. */
function RefreshButton() {
  const [turning, setTurning] = useState(false);
  const busy = S.refreshing.value;
  useEffect(() => {
    if (busy) setTurning(true);
  }, [busy]);
  return (
    <button
      type="button"
      class={`iconbtn refresh ${turning ? "turning" : ""}`}
      title={t("refresh")}
      aria-label={t("refresh")}
      aria-busy={busy}
      onClick={() => {
        setTurning(true);
        void S.refresh();
      }}
      onAnimationIteration={() => {
        if (!S.refreshing.value) setTurning(false);
      }}
    >
      <Icon name="refresh" />
    </button>
  );
}

/** How the open folder is ordered and shown. The order belongs to the folder;
 *  "use for all folders" makes it the default. */
function ViewMenu() {
  const sort = S.listSort.value;
  const p = S.prefs.value;
  const role = S.currentBox.value?.role;
  const sentLike = role === "sent" || role === "drafts";
  const pickBy = (by: S.SortBy) => {
    // Each key starts the way it is mostly wanted: newest, largest, A.
    if (by !== sort.by) S.setFolderSort({ by, desc: by === "date" || by === "size" });
  };
  const keys: [S.SortBy, string][] = [
    ["date", t("sortDate")],
    ["from", sentLike ? t("sortTo") : t("sortFrom")],
    ["subject", t("sortSubject")],
    ["size", t("sortSize")],
  ];
  const orders: [boolean, string][] =
    sort.by === "date"
      ? [
          [true, t("newestFirst")],
          [false, t("oldestFirst")],
        ]
      : sort.by === "size"
        ? [
            [true, t("largestFirst")],
            [false, t("smallestFirst")],
          ]
        : [
            [false, t("aToZ")],
            [true, t("zToA")],
          ];
  return (
    <Menu icon="sort" label={t("viewOptions")} wide marked={S.folderHasOwnSort.value}>
      {(close) => (
        <>
          <MenuLabel>{t("sortBy")}</MenuLabel>
          {keys.map(([by, label]) => (
            <MenuItem key={by} label={label} checked={sort.by === by} onClick={() => pickBy(by)} />
          ))}
          <MenuDivider />
          <MenuLabel>{t("order")}</MenuLabel>
          {orders.map(([desc, label]) => (
            <MenuItem key={label} label={label} checked={sort.desc === desc} onClick={() => sort.desc !== desc && S.setFolderSort({ ...sort, desc })} />
          ))}
          <MenuDivider />
          <MenuLabel>{t("view")}</MenuLabel>
          <MenuItem label={t("groupByDate")} checked={p.groupByDate} onClick={() => S.setPrefs({ ...p, groupByDate: !p.groupByDate })} />
          <MenuItem label={t("showPreview")} checked={p.showPreview} onClick={() => S.setPrefs({ ...p, showPreview: !p.showPreview })} />
          <MenuItem
            label={t("compactRows")}
            checked={p.density === "compact"}
            onClick={() => S.setPrefs({ ...p, density: p.density === "compact" ? "comfortable" : "compact" })}
          />
          <MenuDivider />
          <MenuItem
            icon="checkAll"
            label={t("sortAllFolders")}
            onClick={() => {
              close();
              S.setDefaultSort(sort);
              S.toast(t("sortAllDone"));
            }}
          />
          {S.folderHasOwnSort.value && (
            <MenuItem
              icon="refresh"
              label={t("sortReset")}
              onClick={() => {
                close();
                S.resetFolderSort();
              }}
            />
          )}
        </>
      )}
    </Menu>
  );
}

const TIPS: { insert: string; show: string; tip: Key; run?: boolean }[] = [
  { insert: "from:", show: "from:anna", tip: "tipFrom" },
  { insert: "to:", show: "to:bob", tip: "tipTo" },
  { insert: "subject:", show: "subject:invoice", tip: "tipSubject" },
  { insert: '"', show: '"exact phrase"', tip: "tipPhrase" },
  { insert: "-", show: "-word", tip: "tipNot" },
  { insert: "is:unread", show: "is:unread", tip: "tipUnread", run: true },
  { insert: "is:starred", show: "is:starred", tip: "tipStarred", run: true },
  { insert: "has:attachment", show: "has:attachment", tip: "tipAttachment", run: true },
  { insert: "after:", show: "after:2026-01-31", tip: "tipAfter" },
  { insert: "before:", show: "before:2026-03-01", tip: "tipBefore" },
  { insert: "newer_than:7d", show: "newer_than:7d", tip: "tipNewer", run: true },
  { insert: "larger:5M", show: "larger:5M", tip: "tipLarger", run: true },
];

const FILTERS: [S.ListFilter, Key][] = [
  ["all", "filterAll"],
  ["unread", "filterUnread"],
  ["starred", "filterStarred"],
  ["attachment", "filterAttachment"],
];

const escapeRe = (s: string) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

/** A search waits until typing pauses, and not for half an operator. */
const SEARCH_DELAY = 380;
const worthSearching = (text: string) => {
  const q = text.trim();
  return q === "" || (q.length >= 2 && !/(^|\s)-?[\p{L}_]+:$/u.test(q) && (q.match(/"/g) || []).length % 2 === 0);
};

export function MessageList() {
  const box = S.currentBox.value;
  const sel = [...S.selected.value];
  const text = S.searchText.value;
  const [help, setHelp] = useState(false);
  const sentinel = useRef<HTMLDivElement>(null);
  const scroller = useRef<HTMLDivElement>(null);
  const searchRef = useRef<HTMLInputElement>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const sort = S.listSort.value;
  const everywhere = S.searchScope.value === "all" && !!S.query.value;

  const type = (value: string, now = false) => {
    S.searchText.value = value;
    clearTimeout(timer.current);
    if (now) void S.search(value);
    else if (worthSearching(value)) {
      timer.current = setTimeout(() => {
        // Only if the field still says so: the folder may have been opened anew meanwhile.
        if (S.searchText.value === value) void S.search(value);
      }, SEARCH_DELAY);
    }
  };
  useEffect(() => () => clearTimeout(timer.current), []);
  // A typed search that is still waiting must not fire in another folder.
  useEffect(() => clearTimeout(timer.current), [S.current.value]);
  useEffect(() => {
    const el = sentinel.current;
    if (!el) return;
    const io = new IntersectionObserver((entries) => {
      if (entries[0].isIntersecting && !S.listLoading.value && S.items.value.length < S.total.value) void S.loadList(true);
    });
    io.observe(el);
    return () => io.disconnect();
  }, [S.current.value, S.query.value]);
  // A new list starts at its top.
  useEffect(() => {
    if (scroller.current) scroller.current.scrollTop = 0;
  }, [S.current.value, S.query.value, S.listFilter.value, S.searchScope.value, sort.by, sort.desc]);

  const allRead = sel.length > 0 && sel.every((key) => S.items.value.find((m) => m.key === key)?.seen);
  const words = S.searchWords(S.query.value);
  const re = words.length ? new RegExp(`(${words.map(escapeRe).join("|")})`, "gi") : null;
  const grouped = S.prefs.value.groupByDate && sort.by === "date" && !S.sortFallback.value;
  const loadingFirst = S.listLoading.value && !S.items.value.length;
  const rows = [];
  let lastGroup = "";
  let groups = 0;
  for (const m of S.items.value) {
    if (grouped) {
      const g = S.dateGroup(m.date, language());
      if (g && g !== lastGroup) {
        lastGroup = g;
        rows.push(
          <li key={`group:${groups++}:${g}`} class="group" role="presentation">
            {g}
          </li>,
        );
      }
    }
    rows.push(<Row key={m.key} m={m} re={re} showFolder={everywhere} showSize={sort.by === "size"} />);
  }
  return (
    <section class={`list ${sel.length ? "selecting" : ""}`} aria-label={box ? S.displayName(box) : ""}>
      <header class="list-head">
        {sel.length ? (
          <div class="bulk">
            <IconButton icon="x" label={t("cancel")} onClick={() => (S.selected.value = new Set())} />
            <span class="bulk-count">{t("nSelected", sel.length)}</span>
            {sel.length < S.items.value.length && <IconButton icon="checkAll" label={t("selectAll")} onClick={() => S.selectAll()} />}
            <span class="grow" />
            <IconButton icon={allRead ? "mail" : "mailOpen"} label={allRead ? t("markUnread") : t("markRead")} onClick={() => void S.setFlag(sel, "seen", !allRead)} />
            {S.byRole("archive") && box?.role !== "archive" && <IconButton icon="archive" label={t("archive")} onClick={() => S.archive(sel)} />}
            <MoveMenu ids={() => sel} />
            <IconButton icon="trash" label={t("delete")} onClick={() => void S.remove(sel)} />
          </div>
        ) : (
          <>
            <div class="list-title">
              <IconButton icon="menu" label={t("menu")} class="only-narrow" onClick={() => (S.railOpen.value = true)} />
              <h1>{box ? S.displayName(box) : ""}</h1>
              <span class="count">{S.total.value > 0 ? S.total.value.toLocaleString() : ""}</span>
              <span class="grow" />
              <ViewMenu />
              <RefreshButton />
            </div>
            <form
              class="searchbox"
              role="search"
              onSubmit={(e) => {
                e.preventDefault();
                type(text, true);
              }}
            >
              <Icon name="search" size={16} />
              <input
                ref={searchRef}
                id="search"
                type="search"
                placeholder={t("search")}
                aria-label={t("search")}
                autocomplete="off"
                spellcheck={false}
                value={text}
                onInput={(e) => type((e.target as HTMLInputElement).value)}
                onKeyDown={(e) => {
                  if (e.key === "Escape") {
                    e.stopPropagation();
                    setHelp(false);
                    type("", true);
                    (e.target as HTMLInputElement).blur();
                  }
                }}
              />
              {text && <IconButton icon="x" label={t("clearSearch")} onClick={() => type("", true)} />}
              <IconButton icon="help" label={t("searchHelp")} active={help} onClick={() => setHelp(!help)} />
            </form>
            {help && (
              <div class="search-help">
                <p>{t("searchHelpIntro")}</p>
                <div class="tips">
                  {TIPS.map((x) => (
                    <button
                      type="button"
                      key={x.show}
                      title={t(x.tip)}
                      onClick={() => {
                        const base = text && !text.endsWith(" ") ? `${text} ` : text;
                        type(base + x.insert, !!x.run);
                        if (x.run) setHelp(false);
                        searchRef.current?.focus();
                      }}
                    >
                      <code>{x.show}</code>
                      <span>{t(x.tip)}</span>
                    </button>
                  ))}
                </div>
              </div>
            )}
            <div class="filters" role="group" aria-label={t("filterLabel")}>
              {FILTERS.map(([f, label]) => (
                <button type="button" key={f} class={S.listFilter.value === f ? "on" : ""} aria-pressed={S.listFilter.value === f} onClick={() => S.setFilter(f)}>
                  {t(label)}
                </button>
              ))}
            </div>
          </>
        )}
        <div class={`list-progress ${S.listLoading.value || S.refreshing.value ? "on" : ""}`} aria-hidden="true" />
      </header>
      <div class="list-scroll" ref={scroller}>
        {S.query.value && (
          <div class="list-note">
            <span class="note-text">{t("searching", S.query.value)}</span>
            <span class="segmented tiny" role="radiogroup" aria-label={t("searchScope")}>
              {(["folder", "all"] as const).map((scope) => (
                <button type="button" key={scope} role="radio" aria-checked={S.searchScope.value === scope} class={S.searchScope.value === scope ? "on" : ""} onClick={() => S.setScope(scope)}>
                  {scope === "folder" ? t("scopeFolder") : t("scopeAll")}
                </button>
              ))}
            </span>
          </div>
        )}
        <ul class={`rows ${S.listLoading.value && S.items.value.length && !loadingFirst ? "stale" : ""}`}>{rows}</ul>
        {!S.items.value.length && !S.listLoading.value && (
          <div class="empty">
            <Icon name={S.query.value ? "search" : S.listFilter.value !== "all" ? "check" : "inbox"} size={34} />
            <strong>{t("empty")}</strong>
            <span>{S.query.value ? t("noResults") : S.listFilter.value !== "all" ? t("noFiltered") : t("emptyHint")}</span>
          </div>
        )}
        {loadingFirst && (
          <ul class="rows skeleton" aria-label={t("loading")}>
            {[0, 1, 2, 3, 4, 5, 6].map((i) => (
              <li key={i} class="row">
                <span />
                <span class="row-main">
                  <i class="bone w40" />
                  <i class="bone w70" />
                  <i class="bone w90" />
                </span>
              </li>
            ))}
          </ul>
        )}
        {S.listLoading.value && S.items.value.length > 0 && S.items.value.length < S.total.value && (
          <div class="list-loading">
            <Spinner />
          </div>
        )}
        <div ref={sentinel} class="sentinel" />
      </div>
      <Resizer which="list" label={t("resizeList")} />
    </section>
  );
}

/** Shows message HTML inside a frame that cannot run script. The document it
 *  loads is cleaned on the server and carries its own content policy. */
function MailFrame({ src }: { src: string }) {
  const ref = useRef<HTMLIFrameElement>(null);
  const [height, setHeight] = useState(160);
  useEffect(() => {
    const frame = ref.current;
    if (!frame) return;
    let ro: ResizeObserver | undefined;
    const measure = () => {
      try {
        const doc = frame.contentDocument;
        if (doc?.body) setHeight(Math.max(120, doc.body.scrollHeight + 2));
      } catch {
        // not readable: keep the current height
      }
    };
    const onLoad = () => {
      measure();
      try {
        const body = frame.contentDocument?.body;
        if (body) {
          ro = new ResizeObserver(measure);
          ro.observe(body);
        }
      } catch {
        // ignore
      }
    };
    frame.addEventListener("load", onLoad);
    return () => {
      frame.removeEventListener("load", onLoad);
      ro?.disconnect();
    };
  }, [src]);
  return (
    <iframe
      ref={ref}
      class="mailframe"
      title="message"
      src={src}
      sandbox="allow-same-origin allow-popups allow-popups-to-escape-sandbox"
      referrerpolicy="no-referrer"
      style={{ height: `${height}px` }}
    />
  );
}

const URL_RE = /(https?:\/\/[^\s<>"')\]]+)/g;

function PlainText({ text }: { text: string }) {
  const lines = text.replace(/\r\n/g, "\n").split("\n");
  return (
    <div class="plain">
      {lines.map((line, i) => (
        <div key={i} class={line.startsWith(">") ? "quoted" : ""}>
          {line === ""
            ? " "
            : line.split(URL_RE).map((part, j) =>
                j % 2 === 1 ? (
                  <a href={part} target="_blank" rel="noopener noreferrer nofollow">
                    {part}
                  </a>
                ) : (
                  part
                ),
              )}
        </div>
      ))}
    </div>
  );
}

function People({ label, list }: { label: string; list: S.Addr[] }) {
  if (!list.length) return null;
  return (
    <div class="people">
      <span class="people-label">{label}</span>
      <span>
        {list.map((a, i) => (
          <span key={i} title={a.email}>
            {i > 0 ? ", " : ""}
            {a.name ? `${a.name} <${a.email}>` : a.email}
          </span>
        ))}
      </span>
    </div>
  );
}

function CertDetails({ c, sig }: { c: S.CertInfo; sig?: S.SignatureReport }) {
  const stored = S.certStore.value.find((x) => x.fingerprint === c.fingerprint);
  const fp = c.fingerprint.toUpperCase().match(/.{2}/g)!.join(":");
  return (
    <div class="sec-details">
      <dl>
        <dt>{t("from")}</dt>
        <dd>
          {c.name} {c.emails.length > 0 && <span class="muted">&lt;{c.emails.join(", ")}&gt;</span>}
        </dd>
        <dt>{t("details")}</dt>
        <dd>
          {t("issuedBy", c.issuer)} · {t("validUntil", S.fmtDateLong(c.not_after))} · {c.key}
        </dd>
        {sig?.signed_at && (
          <>
            <dt>{t("date")}</dt>
            <dd>{t("signedAt", S.fmtDateLong(sig.signed_at))}</dd>
          </>
        )}
        <dt>{t("fingerprint")}</dt>
        <dd class="mono">{fp}</dd>
      </dl>
      {(sig?.trust_detail || c.trust_detail) && <p class="muted">{sig?.trust_detail || c.trust_detail}</p>}
      {sig?.weak && <p class="warn-text">{t("sigWeak")}</p>}
      <p class="muted small">{t("revocationNote")}</p>
      <div class="sec-actions">
        {stored?.pinned ? (
          <button type="button" class="ghost small" onClick={() => S.setPinned(c.fingerprint, false)}>
            {t("untrustThis")}
          </button>
        ) : (
          c.trust !== "trusted" && (
            <button
              type="button"
              class="ghost small"
              onClick={() => {
                S.addCerts([c], "manual");
                S.toast(t("certSaved"));
              }}
            >
              <Icon name="check" size={14} />
              {t("trustThis")}
            </button>
          )
        )}
      </div>
    </div>
  );
}

/** What S/MIME says about the open message: a line of chips, details on click. */
function SecurityStrip({ v }: { v: S.MessageView }) {
  const [open, setOpen] = useState(false);
  const enc = v.security?.encrypted;
  const sig = v.security?.signed;
  if (!enc && !sig) return null;
  let sigChip = null;
  if (sig) {
    const who = sig.signer ? sig.signer.emails[0] || sig.signer.name : "?";
    let tone = "warn";
    let text = t("sigUnchecked");
    let icon = "alert";
    if (sig.status === "invalid") {
      tone = "bad";
      text = t("sigInvalid");
    } else if (sig.status === "valid" && sig.signer) {
      icon = "seal";
      const pinned = S.certStore.value.some((x) => x.fingerprint === sig.signer!.fingerprint && x.pinned);
      if (!sig.signer_matches_from) text = t("sigMismatch", who);
      else if (sig.trust === "trusted") {
        tone = "ok";
        text = t("sigVerified", who);
      } else if (pinned) {
        tone = "ok";
        text = t("sigTrustedByYou", who);
      } else if (sig.trust === "expired") text = t("sigExpired", who);
      else text = t("sigUntrusted", who);
    }
    sigChip = (
      <button type="button" class={`sec-chip ${tone}`} aria-expanded={open} onClick={() => setOpen(!open)} title={sig.detail || undefined}>
        <Icon name={icon} size={14} />
        <span>{text}</span>
        <Icon name="chevron" size={13} />
      </button>
    );
  }
  return (
    <div class="sec">
      <div class="sec-row">
        {enc?.status === "decrypted" && (
          <span class="sec-chip ok">
            <Icon name="lock" size={14} />
            <span>{t("encDecrypted", enc.algorithm)}</span>
          </span>
        )}
        {sigChip}
      </div>
      {open && sig?.signer && <CertDetails c={sig.signer} sig={sig} />}
      {open && sig && !sig.signer && <p class="muted small">{sig.detail}</p>}
    </div>
  );
}

/** Shown instead of the body when an encrypted message cannot be opened. */
function Locked({ enc }: { enc: S.EncryptionReport }) {
  const text = enc.status === "no_key" ? t("encNoKey") : enc.status === "not_for_you" ? t("encNotForYou") : t("encFailed");
  return (
    <div class="locked">
      <Icon name="lock" size={30} />
      <strong>{text}</strong>
      <span class="muted">{enc.status === "no_key" ? (S.ownKey.value?.invalid ? t("keyInvalid") : t("encNoKeyHint")) : enc.detail}</span>
      {enc.status === "no_key" && (
        <button type="button" class="ghost" onClick={() => (S.dialog.value = { kind: "settings", tab: "security" })}>
          <Icon name="key" size={15} />
          {t("openSettings")}
        </button>
      )}
    </div>
  );
}

export function Reader() {
  const id = S.openId.value;
  const ref = S.openRef.value;
  const v = S.openView.value;
  const row = S.openSummary.value;
  const [asText, setAsText] = useState(false);
  const [details, setDetails] = useState(false);
  useEffect(() => {
    setAsText(S.prefs.value.preferText);
    setDetails(false);
  }, [id]);
  if (!id || !ref) {
    return (
      <section class="reader empty-reader">
        <div class="empty">
          <Icon name="mailOpen" size={40} />
          <span>{t("selectHint")}</span>
        </div>
      </section>
    );
  }
  const box = S.boxById(ref.mailbox);
  const mailbox = ref.mailbox;
  const mid = ref.id;
  const from = v?.from[0];
  const files = v ? v.attachments.filter((a) => !a.inline) : [];
  const isDraft = box?.role === "drafts";
  const junk = S.byRole("junk");
  const inbox = S.byRole("inbox");
  return (
    <section class="reader" aria-label={v?.subject || ""}>
      <header class="reader-bar">
        <IconButton icon="back" label={t("back")} class="only-narrow" onClick={() => S.closeMessage()} />
        {isDraft ? (
          <button type="button" class="primary small" disabled={!v} onClick={() => S.editDraft()}>
            <Icon name="pencil" size={15} />
            <span class="btn-label">{t("editDraft")}</span>
          </button>
        ) : (
          <>
            <button type="button" class="primary small" disabled={!v} onClick={() => S.replyTo(false)}>
              <Icon name="reply" size={15} />
              <span class="btn-label">{t("reply")}</span>
            </button>
            <IconButton icon="replyAll" label={t("replyAll")} disabled={!v} onClick={() => S.replyTo(true)} />
            <IconButton icon="forward" label={t("forward")} disabled={!v} onClick={() => S.forwardOpen()} />
          </>
        )}
        <span class="grow" />
        {row && <IconButton icon="star" label={row.flagged ? t("unstar") : t("star")} fill={row.flagged} active={row.flagged} class="starbtn" onClick={() => void S.setFlag([id], "flagged", !row.flagged)} />}
        {S.byRole("archive") && box?.role !== "archive" && !isDraft && <IconButton icon="archive" label={t("archive")} onClick={() => S.archive([id])} />}
        <MoveMenu ids={() => [id]} />
        <IconButton icon="trash" label={t("delete")} onClick={() => void S.remove([id])} />
        <Menu icon="more" label={t("more")}>
          {(close) => (
            <>
              <MenuItem
                icon="mail"
                label={t("markUnread")}
                onClick={() => {
                  close();
                  void S.setFlag([id], "seen", false);
                  S.closeMessage();
                }}
              />
              {junk && box?.role !== "junk" && (
                <MenuItem
                  icon="junk"
                  label={t("markJunk")}
                  onClick={() => {
                    close();
                    void S.moveTo([id], junk);
                  }}
                />
              )}
              {inbox && box?.role === "junk" && (
                <MenuItem
                  icon="inbox"
                  label={t("notJunk")}
                  onClick={() => {
                    close();
                    void S.moveTo([id], inbox);
                  }}
                />
              )}
              {v?.has_html && (
                <MenuItem
                  icon={asText ? "image" : "drafts"}
                  label={asText ? t("showHtml") : t("showText")}
                  onClick={() => {
                    close();
                    setAsText(!asText);
                  }}
                />
              )}
              <MenuItem
                icon="code"
                label={t("viewSource")}
                onClick={() => {
                  close();
                  void S.viewSource(id);
                }}
              />
              <MenuItem icon="download" label={t("download")} href={S.messageUrl("raw", mailbox, mid)} onClick={close} />
            </>
          )}
        </Menu>
      </header>
      <div class="reader-scroll">
        {!v ? (
          <div class="reader-loading">
            <Spinner />
          </div>
        ) : (
          <article key={id}>
            <h1 class="subject">{v.subject || t("noSubject")}</h1>
            <div class="sender">
              <Avatar name={from?.name} email={from?.email || "?"} size={40} />
              <div class="sender-text">
                <div class="sender-line">
                  <strong>{from ? from.name || from.email : "—"}</strong>
                  {from?.name && <span class="sender-mail">{from.email}</span>}
                  <span class="grow" />
                  <time>{S.fmtDateLong(v.date)}</time>
                </div>
                <button type="button" class="to-line" onClick={() => setDetails(!details)} aria-expanded={details}>
                  {t("to")}: {S.who([...v.to, ...v.cc], "—")}
                  <Icon name="chevron" size={13} />
                </button>
                {details && (
                  <div class="details">
                    <People label={t("from")} list={v.from} />
                    <People label={t("to")} list={v.to} />
                    <People label={t("cc")} list={v.cc} />
                    <People label={t("bcc")} list={v.bcc} />
                    {v.reply_to.length > 0 && <People label="Reply-To" list={v.reply_to} />}
                    <div class="people">
                      <span class="people-label">{t("date")}</span>
                      <span>{S.fmtDateLong(v.date)}</span>
                    </div>
                  </div>
                )}
              </div>
            </div>
            <SecurityStrip v={v} />
            {v.has_html && !asText && v.remote_images && !S.showImages.value && (
              <div class="banner">
                <Icon name="shield" size={16} />
                <span>
                  {!v.can_load_images
                    ? t("imagesBlocked")
                    : S.prefs.value.images === "never"
                      ? t("imagesBlockedSetting")
                      : v.security?.encrypted
                        ? t("encryptedImages")
                        : t("imagesHidden")}
                </span>
                {v.can_load_images && S.prefs.value.images !== "never" && (
                  <>
                    <button type="button" class="link" onClick={() => (S.showImages.value = true)}>
                      {t("showImages")}
                    </button>
                    {from && !v.security?.encrypted && (
                      <button type="button" class="link" onClick={() => S.trustSender(from.email)}>
                        {t("alwaysFromSender", from.email)}
                      </button>
                    )}
                  </>
                )}
              </div>
            )}
            <div class="body">
              {v.security?.encrypted && v.security.encrypted.status !== "decrypted" ? (
                <Locked enc={v.security.encrypted} />
              ) : v.has_html && !asText ? (
                <MailFrame key={`${id}:${S.showImages.value}`} src={S.messageUrl("html", mailbox, mid, S.showImages.value ? { images: 1 } : {})} />
              ) : (
                <PlainText text={v.text} />
              )}
            </div>
            {files.length > 0 && (
              <div class="attachments">
                <div class="attachments-title">
                  <Icon name="clip" size={15} />
                  {files.length === 1 ? t("attachment") : t("attachments", files.length)}
                </div>
                <div class="chips">
                  {files.map((a) => (
                    <a
                      key={a.part}
                      class="chip"
                      href={S.messageUrl("part", mailbox, mid, { part: a.part })}
                      download={a.name}
                      title={a.name}
                      onClick={(e) => {
                        // Encrypted messages need the key, which a plain link cannot carry.
                        if (v.security?.encrypted) {
                          e.preventDefault();
                          void S.downloadPart(mailbox, mid, a);
                        }
                      }}
                    >
                      <Icon name={a.mime.startsWith("image/") ? "image" : "drafts"} size={18} />
                      <span class="chip-text">
                        <span class="chip-name">{a.name}</span>
                        <span class="chip-size">{S.fmtSize(a.size)}</span>
                      </span>
                      <Icon name="download" size={15} />
                    </a>
                  ))}
                </div>
              </div>
            )}
          </article>
        )}
      </div>
    </section>
  );
}
