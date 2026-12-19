// Remove the single-use ticket before waiting for the crypto module, including
// on browsers that cannot load WebAssembly. A second scan can reuse this tab.
function hasTicket(): boolean {
  return new URLSearchParams(location.hash.slice(1)).has("ticket");
}

window.addEventListener("hashchange", () => {
  if (hasTicket()) location.reload();
});

// pagehide closes the socket and destroys its session keys. A page restored
// from the back/forward cache must authenticate again before taking input.
window.addEventListener("pageshow", event => {
  if (event.persisted) location.reload();
});

async function start(): Promise<void> {
  const fragment = location.hash;
  if (hasTicket() || new URLSearchParams(fragment.slice(1)).has("from")) {
    history.replaceState(null, "", location.pathname + location.search);
  }
  try {
    if (typeof WebAssembly === "undefined" || !globalThis.crypto?.getRandomValues) {
      throw new Error("crypto_unavailable");
    }
    const { boot } = await import("./app.ts");
    await boot(fragment);
  } catch {
    document.getElementById("conn-label")!.textContent = "无法建立加密连接";
    const banner = document.getElementById("pairing-banner")!;
    banner.textContent = "未能加载加密功能。请检查局域网连接，使用支持 WebAssembly 的浏览器重新扫码。";
    banner.classList.remove("hidden");
  }
}

void start();
