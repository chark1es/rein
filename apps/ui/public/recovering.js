// The recovering page's words in the app's language (ADR-220). The app keeps
// the reader's choice under `rein.locale` (src/lib/i18n/index.ts); without
// one, the system's languages decide, as in the app.
(() => {
  const strings = {
    en: {
      title: "rein’s window stopped working",
      body: "It closed unexpectedly a few times. rein reloads it on its own in a moment.",
    },
    "zh-CN": {
      title: "rein 窗口停止响应",
      body: "它多次意外关闭。rein 稍后会自动重新加载。",
    },
    es: {
      title: "La ventana de rein dejó de funcionar",
      body: "Se cerró inesperadamente varias veces. rein la volverá a cargar sola en un momento.",
    },
    ja: {
      title: "rein のウィンドウが動作を停止しました",
      body: "予期せず何度か終了しました。まもなく rein が自動的に再読み込みします。",
    },
  };
  const match = (tag) => {
    const lower = String(tag || "")
      .trim()
      .toLowerCase()
      .replace(/_/g, "-");
    const [language, ...rest] = lower.split("-");
    if (language === "en" || language === "es" || language === "ja") return language;
    if (language === "zh") {
      if (rest.includes("hant")) return null;
      const region = rest.find((part) => part.length === 2);
      if (region === "tw" || region === "hk" || region === "mo") return null;
      return "zh-CN";
    }
    return null;
  };
  let locale = null;
  try {
    const saved = window.localStorage.getItem("rein.locale");
    if (saved && strings[saved]) locale = saved;
  } catch {
    // Storage can be refused; the system's languages decide.
  }
  if (!locale) {
    for (const tag of navigator.languages || [navigator.language]) {
      locale = match(tag);
      if (locale) break;
    }
  }
  const words = strings[locale || "en"];
  document.documentElement.lang = locale || "en";
  document.getElementById("title").textContent = words.title;
  document.getElementById("body").textContent = words.body;
})();
