/* Runs before the page (ADR-270). It is joined onto one line, so every
   statement ends in a semicolon and no comment starts with two slashes. */
function (measure) {
  var host = window.parent;
  if (document.currentScript) document.currentScript.remove();
  /* The policy does not cover these, and a page has no use for them. */
  ["RTCPeerConnection", "webkitRTCPeerConnection", "WebTransport"].forEach(function (name) {
    try { delete window[name]; } catch (error) { window[name] = undefined; }
  });
  /* Not in a frame: the preflight measures the page itself. */
  if (host === window) return;
  var post = host.postMessage.bind(host);
  var sheet = document.getElementById("rein-page");
  var base = sheet ? sheet.textContent : "";
  var INIT = "rein-page-init";
  var links = 0;
  var last = 0;
  var queued = false;

  function send(message) {
    message.jsonrpc = "2.0";
    post(message, "*");
  }

  /* rein's colours, as the variables the page may use. */
  function dress(context) {
    if (!context) return;
    var theme = context.theme;
    if (theme === "light" || theme === "dark") {
      document.documentElement.setAttribute("data-theme", theme);
      var meta = document.querySelector('meta[name="color-scheme"]');
      if (meta) meta.content = theme;
    }
    var variables = (context.styles && context.styles.variables) || {};
    var rules = "";
    Object.keys(variables).forEach(function (name) {
      var value = variables[name];
      if (!/^--[a-z0-9-]+$/i.test(name)) return;
      if (typeof value !== "string" || /[{};<]/.test(value)) return;
      rules += name + ":" + value + ";";
    });
    if (sheet && rules) sheet.textContent = base + ":root{" + rules + "}";
  }

  function report() {
    queued = false;
    var height = measure().height;
    if (!height || height === last) return;
    last = height;
    send({ method: "ui/notifications/size-changed", params: { height: height } });
  }
  function queue() {
    if (queued) return;
    queued = true;
    setTimeout(report, 16);
  }

  window.addEventListener("message", function (event) {
    var data = event.data;
    if (event.source !== host || !data || data.jsonrpc !== "2.0") return;
    if (data.id === INIT && data.result) {
      dress(data.result.hostContext);
      send({ method: "ui/notifications/initialized", params: {} });
    } else if (data.method === "ui/notifications/host-context-changed") {
      dress(data.params);
    }
  });

  /* A link never replaces the page: rein asks the person, then opens it. */
  window.addEventListener("click", function (event) {
    if (event.defaultPrevented) return;
    var target = event.target;
    var link = target && target.closest ? target.closest("a[href], area[href]") : null;
    if (!link) return;
    var href = (link.getAttribute("href") || "").trim();
    event.preventDefault();
    if (href.charAt(0) === "#") {
      var name = href.slice(1);
      try { name = decodeURIComponent(name); } catch (error) { name = href.slice(1); }
      var place = name ? document.getElementById(name) : document.documentElement;
      if (place) place.scrollIntoView();
    } else if (/^https?:\/\//i.test(href)) {
      links += 1;
      send({ id: "rein-page-link-" + links, method: "ui/open-link", params: { url: href } });
    }
  });

  function watch() {
    if (window.ResizeObserver) {
      var observer = new ResizeObserver(queue);
      observer.observe(document.documentElement);
      if (document.body) observer.observe(document.body);
    }
    queue();
  }
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", watch);
  else watch();
  window.addEventListener("load", queue);
  window.addEventListener("resize", queue);
  send({ id: INIT, method: "ui/initialize", params: {
    protocolVersion: "2026-01-26",
    appInfo: { name: "rein-page", version: "1" },
    appCapabilities: {}
  } });
}
