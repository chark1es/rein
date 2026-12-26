/**
 * Runs an agent's script in a page with cookies and storage out of its reach
 * (ADR-275), and answers with what it returned as text. Like the desktop's it
 * is a rule, not a wall: the wall is the private tab, which has no session of
 * the person's, and scripts run in no other kind.
 */
function reinGuard(run) {
  const undo = [];
  const deny = () => {
    throw new Error("rein keeps cookies and storage from scripts");
  };
  const close = (start, name) => {
    let owner = start;
    while (owner && !Object.hasOwn(owner, name)) owner = Object.getPrototypeOf(owner);
    if (!owner) return true;
    const before = Object.getOwnPropertyDescriptor(owner, name);
    if (!before.configurable) return false;
    Object.defineProperty(owner, name, {
      configurable: true,
      enumerable: before.enumerable,
      get: deny,
      set: deny,
    });
    undo.push(() => Object.defineProperty(owner, name, before));
    return true;
  };
  const doors = [
    [document, ["cookie"]],
    [window, ["localStorage", "sessionStorage", "indexedDB", "caches", "cookieStore", "open"]],
    [navigator, ["credentials", "serviceWorker"]],
    [HTMLIFrameElement.prototype, ["contentWindow", "contentDocument"]],
  ];
  try {
    for (const [owner, names] of doors) {
      for (const name of names) if (!close(owner, name)) return { error: "not_guarded" };
    }
    const value = run.call(undefined);
    if (value && typeof value.then === "function") return { error: "promise" };
    let text;
    if (typeof value === "string") text = value;
    else if (value instanceof Element) text = value.outerHTML.slice(0, 2000);
    else {
      try {
        text = JSON.stringify(value, null, 2);
      } catch {
        text = String(value);
      }
    }
    text = String(text);
    return { ok: true, text: text.slice(0, 32000), truncated: text.length > 32000 };
  } catch (caught) {
    return { error: "threw", message: String((caught && caught.message) || caught).slice(0, 500) };
  } finally {
    for (const back of undo.reverse()) back();
  }
}
