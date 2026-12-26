import { act } from "@testing-library/react";
import { SECOND_PRESS_MS } from "@/components/common/twoStep";

/** The pause a person makes before the second press of `useTwoStep` counts. */
export async function pauseBeforeConfirming(): Promise<void> {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, SECOND_PRESS_MS + 20));
  });
}
