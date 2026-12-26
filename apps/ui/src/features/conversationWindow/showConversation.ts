/**
 * Puts a conversation window's own conversation on screen.
 *
 * The window's boot address names the thread and its computer
 * (`windowConversation`). That computer may still be connecting when the page
 * starts, so the thread opens once it is here. The person opening another
 * thread meanwhile wins.
 */
import { windowConversation } from "@/lib/platform/conversationWindow";
import { connectedMachines, getState, openThread, store } from "@/lib/store/appStore";
import { splitThreadId } from "@/lib/store/machines";

/** Opens it when its computer is connected; false while it is not. */
export function showWindowConversation(): boolean {
  const conversation = windowConversation();
  if (conversation === null) return true;
  const { machine, threadId } = splitThreadId(conversation);
  const state = getState();
  if (machine === null || machine === state.focus) {
    openThread(threadId);
    return true;
  }
  if (!connectedMachines(state).includes(machine)) return false;
  openThread(conversation);
  return true;
}

/** Opens this window's conversation as soon as it can. Returns the stop. */
export function startConversationWindow(): () => void {
  if (windowConversation() === null || showWindowConversation()) return () => undefined;
  let stopped = false;
  let unsubscribe = () => {};
  const stop = () => {
    stopped = true;
    unsubscribe();
  };
  unsubscribe = store.subscribe(() => {
    if (stopped) return;
    if (getState().ui.route.kind === "thread") {
      stop();
      return;
    }
    const conversation = windowConversation();
    const machine = conversation === null ? null : splitThreadId(conversation).machine;
    const state = getState();
    if (machine !== null && !connectedMachines(state).includes(machine)) return;
    // Before opening: opening changes the store, which calls this again.
    stop();
    showWindowConversation();
  });
  return stop;
}
