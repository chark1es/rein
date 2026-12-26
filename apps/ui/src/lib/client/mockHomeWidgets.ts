/**
 * The mock daemon's phone widgets (ADR-276). Its agents are scripted and
 * write none, so the list starts with what they would have made.
 */
import type { HomeWidget, HomeWidgetsRequest, HomeWidgetsView } from "@/gen";

const at = (minutesAgo: number) => new Date(Date.now() - minutesAgo * 60_000).toISOString();

/** The widgets say what the demo's pull requests #482 and #479 show. */
function seeds(): HomeWidget[] {
  return [
    {
      id: "hw_mock_relay",
      title: "Relay retry",
      value: "4 of 6 checks",
      detail: "e2e is running on #479",
      progress: 67,
      rows: [
        { label: "e2e", value: "Running" },
        { label: "deploy-preview", value: "Queued" },
      ],
      thread_id: "thr_b",
      updated_at: at(40),
    },
    {
      id: "hw_mock_auth",
      title: "Flaky auth test",
      value: "4 of 5 checks",
      detail: "e2e still fails on #482",
      progress: 80,
      rows: [
        { label: "unit", value: "Passing" },
        { label: "e2e", value: "Failing" },
      ],
      thread_id: "thr_a",
      updated_at: at(12),
    },
  ];
}

export class MockHomeWidgets {
  private view: HomeWidgetsView;

  /** A computer keeps widgets only for the threads it has. */
  constructor(hasThread: (threadId: string) => boolean) {
    this.view = {
      revision: 1,
      widgets: seeds().filter((widget) => hasThread(widget.thread_id)),
    };
  }

  /** The list after `request`, and whether that changed it. */
  answer(request: HomeWidgetsRequest): { view: HomeWidgetsView; changed: boolean } {
    const widgets =
      request.type === "remove"
        ? this.view.widgets.filter((widget) => widget.id !== request.id)
        : this.view.widgets;
    // Removing one that is already gone is no error and no change.
    const changed = widgets.length !== this.view.widgets.length;
    if (changed) this.view = { revision: this.view.revision + 1, widgets };
    return { view: this.view, changed };
  }
}
