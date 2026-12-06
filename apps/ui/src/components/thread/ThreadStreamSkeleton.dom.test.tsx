// @vitest-environment jsdom
import { cleanup, render } from "@testing-library/react";
import { afterEach, describe, it } from "vitest";

import { expectSkeletonLoad } from "@/test/loading";
import { ThreadStreamSkeleton } from "./ThreadStream";

afterEach(cleanup);

describe("ThreadStreamSkeleton", () => {
  it("waits, then names the load to assistive tech only", async () => {
    render(<ThreadStreamSkeleton />);
    await expectSkeletonLoad("Loading thread");
  });
});
