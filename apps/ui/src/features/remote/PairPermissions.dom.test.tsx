// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { useState } from "react";
import { afterEach, describe, expect, it } from "vitest";

import type { PairScope } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { PairPermissions } from "./PairPermissions";
import { DEFAULT_PAIR_SCOPES } from "./pairingScopes";

await ensureNamespaces(["settings"]);

afterEach(cleanup);

function Harness({ grantable = DEFAULT_PAIR_SCOPES }: { grantable?: readonly PairScope[] }) {
  const [scopes, setScopes] = useState<PairScope[]>(() =>
    DEFAULT_PAIR_SCOPES.filter((scope) => grantable.includes(scope)),
  );
  return (
    <>
      <PairPermissions scopes={scopes} grantable={grantable} host="atlas" onChange={setScopes} />
      <output>{scopes.join(",")}</output>
    </>
  );
}

const chosen = () => screen.getByRole("status").textContent;

describe("what a paired device may do", () => {
  it("starts with everything, narrows to read only and goes back to standard", () => {
    render(<Harness />);
    expect(chosen()).toBe("view,approve,terminal,files,admin");
    expect(screen.getByText(/change settings on atlas/)).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Read only" }));
    expect(chosen()).toBe("view");
    expect(screen.queryByText(/change settings on atlas/)).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Standard" }));
    expect(chosen()).toBe("view,approve,terminal,files,admin");
  });

  it("drops one permission at a time and never the view", () => {
    render(<Harness />);
    fireEvent.click(screen.getByRole("checkbox", { name: /Terminal/ }));
    expect(chosen()).toBe("view,approve,files,admin");
    expect(screen.getByRole<HTMLInputElement>("checkbox", { name: /View threads/ }).disabled).toBe(
      true,
    );
  });

  it("offers only what this device can give, in the presets too", () => {
    render(<Harness grantable={["view", "admin"]} />);
    expect(screen.getAllByRole("checkbox")).toHaveLength(2);
    fireEvent.click(screen.getByRole("button", { name: "Read only" }));
    fireEvent.click(screen.getByRole("button", { name: "Standard" }));
    expect(chosen()).toBe("view,admin");
  });
});
