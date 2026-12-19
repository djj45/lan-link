// A shortcut is a public origin and a local nickname. Navigation keeps all
// pairing material, requests and sockets at their original browser origin.
interface Shortcut {
  origin: string;
  label: string;
}

const KEY = "lan_control_computers_v1";
const DEFAULT_PORT = "9845";

function isLanIPv4(host: string): boolean {
  const parts = host.split(".");
  if (parts.length !== 4 || parts.some(n => !/^(0|[1-9]\d{0,2})$/.test(n) || Number(n) > 255)) return false;
  const [a, b] = parts.map(Number);
  return a === 10 || (a === 172 && b! >= 16 && b! <= 31) || (a === 192 && b === 168);
}

function isDnsHost(host: string): boolean {
  const labels = host.split(".");
  return host.length <= 253 && labels.length > 1 && !host.endsWith(".localhost") &&
    /^[a-z]/.test(labels.at(-1)!) &&
    labels.every(part => /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/.test(part));
}

export function computerOrigin(input: string, preferred = "http:"): string | null {
  // Restrict input to the exact endpoint syntax before browser URL parsing
  // can silently normalize alternate numeric hosts, paths or credentials.
  const matched = /^(?:(https?):\/\/)?([a-z0-9.-]+)(?::([0-9]{1,5}))?\/?$/i.exec(input.trim());
  if (!matched) return null;
  const [, scheme, name, explicitPort] = matched;
  const host = name!.toLowerCase();
  const proto = scheme ? scheme.toLowerCase() + ":" : preferred;
  if (proto !== "https:" && proto !== "http:") return null;
  if (!isLanIPv4(host) && !(proto === "https:" && isDnsHost(host))) return null;
  const port = explicitPort ?? (scheme ? "" : DEFAULT_PORT);
  if (port && (Number(port) <= 0 || Number(port) > 65535)) return null;
  try {
    const url = new URL(proto + "//" + host + (port ? ":" + port : ""));
    return url.hostname === host ? url.origin : null;
  } catch {
    return null;
  }
}

function cleanLabel(text: string): string {
  return [...text.replace(/[\u0000-\u001f\u007f-\u009f\u061c\u200e\u200f\u202a-\u202e\u2066-\u2069]/g, "").trim()]
    .slice(0, 32).join("");
}

export function parseShortcuts(raw: string | null): Shortcut[] {
  try {
    const list: unknown = JSON.parse(raw ?? "[]");
    if (!Array.isArray(list)) return [];
    const seen = new Set<string>();
    const results: Shortcut[] = [];
    for (const item of list) {
      if (typeof item?.origin !== "string" || typeof item.label !== "string") continue;
      const origin = computerOrigin(item.origin);
      if (!origin || origin !== item.origin || seen.has(origin)) continue;
      seen.add(origin);
      results.push({origin, label: cleanLabel(item.label)});
    }
    return results;
  } catch {
    return [];
  }
}

// Only suggest a return address. Never navigate, pair or write storage
// based on an incoming link. A click explicitly confirms the destination.
export function returnOrigin(hash: string, self: string): string | null {
  const params = new URLSearchParams(hash.replace(/^#/, ""));
  const from = params.get("from");
  if (!from || params.size !== 1 || from === self || computerOrigin(from) !== from) return null;
  return from;
}

export function switchUrl(target: string, source: string): string {
  if (computerOrigin(target) !== target) throw new Error("invalid_computer");
  const url = new URL(target);
  if (computerOrigin(source) === source) url.hash = new URLSearchParams({from: source}).toString();
  return url.href;
}

export function bindComputers(fragment: string): void {
  const own = location.origin;
  const dialog = document.getElementById("computers") as HTMLDialogElement;
  const form = document.getElementById("computer-form") as HTMLFormElement;
  const address = document.getElementById("computer-address") as HTMLInputElement;
  const label = document.getElementById("computer-label") as HTMLInputElement;
  const info = document.getElementById("computer-message")!;
  const list = document.getElementById("computer-shortcuts")!;
  const button = document.getElementById("open-computers")!;
  document.getElementById("current-computer")!.textContent = own;
  document.getElementById("computer-name")!.textContent = location.host;
  let previous = returnOrigin(fragment, own);
  let entries: Shortcut[] = [];
  let persistent = true;
  try { entries = parseShortcuts(localStorage.getItem(KEY)).filter(s => s.origin !== own); }
  catch { persistent = false; }

  function save(next: Shortcut[]): void {
    entries = next;
    try { localStorage.setItem(KEY, JSON.stringify(entries)); }
    catch { persistent = false; }
    render();
  }

  function visit(entry: Shortcut): void {
    if (location.protocol === "https:" && entry.origin.startsWith("http:") &&
        !window.confirm("目标使用 HTTP，仅适用于可信网络。确认切换到 " + entry.origin + "？")) return;
    save([entry, ...entries.filter(item => item.origin !== entry.origin)]);
    location.assign(switchUrl(entry.origin, own));
  }

  function render() {
    list.replaceChildren();
    info.textContent = persistent ? "" : "浏览器禁用了存储，这些快捷方式只在本页有效。";
    const rows = entries.slice();
    if (previous && !rows.some(item => item.origin === previous)) rows.unshift({ origin: previous, label: "" });
    for (const entry of rows) {
      const row = document.createElement("div");
      row.className = "computer-row";
      const jump = document.createElement("button");
      jump.type = "button";
      jump.className = "computer-link";
      const title = document.createElement("strong");
      title.textContent = entry.label || (entry.origin === previous ? "返回上一台" : new URL(entry.origin).host);
      const endpoint = document.createElement("span");
      endpoint.textContent = entry.origin;
      jump.append(title, endpoint);
      jump.addEventListener("click", () => visit(entry));
      const remove = document.createElement("button");
      remove.type = "button";
      remove.textContent = "移除";
      remove.className = "chip-toggle";
      remove.setAttribute("aria-label", "移除 " + entry.origin);
      remove.addEventListener("click", () => {
        if (previous === entry.origin) previous = null;
        save(entries.filter(item => item.origin !== entry.origin));
      });
      row.append(jump, remove);
      list.append(row);
    }
  }

  button.addEventListener("click", () => {
    render();
    dialog.showModal();
  });
  document.getElementById("close-computers")!.addEventListener("click", () => dialog.close());
  form.addEventListener("submit", event => {
    event.preventDefault();
    const origin = computerOrigin(address.value, location.protocol);
    if (!origin || origin === own) {
      info.textContent = origin === own
        ? "当前已在这台电脑的页面。"
        : "请填写另一台电脑控制台的本机地址。不要粘贴配对链接或带有路径的地址。";
      address.value = "";
      return;
    }
    const entry = { origin, label: cleanLabel(label.value) };
    if ((event as SubmitEvent).submitter?.id === "save-computer") {
      save([entry, ...entries.filter(item => item.origin !== origin)]);
      form.reset();
    } else {
      visit(entry);
    }
  });
}
