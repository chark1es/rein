/**
 * Keeps the screen on while a person dictates: they speak without touching
 * the phone, and an auto-lock would end the recording. Returns how to let go.
 * A device without the API, or one that refuses (low battery), records as before.
 */
export function keepScreenAwake(): () => void {
  let held: WakeLockSentinel | null = null;
  let over = false;
  const request = () => {
    if (over || document.visibilityState !== "visible") return;
    // Optional: older webviews, and pages not served securely, have none.
    const lock = (navigator as { wakeLock?: WakeLock }).wakeLock;
    lock
      ?.request("screen")
      .then((sentinel) => {
        if (over) void sentinel.release().catch(() => undefined);
        else held = sentinel;
      })
      .catch(() => undefined);
  };
  request();
  // The system drops the lock whenever the page is hidden.
  document.addEventListener("visibilitychange", request);
  return () => {
    over = true;
    document.removeEventListener("visibilitychange", request);
    void held?.release().catch(() => undefined);
    held = null;
  };
}
