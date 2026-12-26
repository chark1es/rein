// The start page's words in the app's language (ADR-261), chosen as in
// recovering.js. After ten seconds it says that rein is still starting: a
// large data upgrade, a slow login shell or a WSL distribution can take that
// long, and the shell opens the app on its own once it knows more.
(() => {
  const strings = {
    en: {
      starting: "Starting rein on this computer…",
      slow: "rein is still starting. This can take a moment after an update or a restart.",
    },
    "zh-CN": {
      starting: "正在此电脑上启动 rein…",
      slow: "rein 仍在启动。更新或重启电脑后可能需要一点时间。",
    },
    es: {
      starting: "Iniciando rein en este equipo…",
      slow: "rein sigue iniciándose. Puede tardar un momento tras una actualización o un reinicio.",
    },
    ja: {
      starting: "このコンピューターで rein を起動しています…",
      slow: "rein はまだ起動中です。更新や再起動のあとは少し時間がかかることがあります。",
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
  const status = document.getElementById("status");
  status.textContent = words.starting;
  setTimeout(() => {
    status.textContent = words.slow;
  }, 10_000);
})();
