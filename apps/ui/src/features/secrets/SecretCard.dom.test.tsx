// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import type { ClientRequest, SecretRequest } from "@/gen";
import type { SecretRequestItem } from "@/lib/store/projection";

const sent = vi.hoisted(() => ({
  requests: [] as ClientRequest[],
  fail: null as unknown,
}));

vi.mock("@/lib/store/appStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/store/appStore")>();
  const client = {
    request: async (body: ClientRequest) => {
      sent.requests.push(body);
      if (sent.fail) throw sent.fail;
      return { type: "ack" };
    },
  };
  return {
    ...actual,
    threadTarget: (id: string) => ({ key: null, threadId: id, client }),
  };
});

import { ensureNamespaces } from "@/lib/i18n";
import { getState } from "@/lib/store/appStore";
import { SecretCard } from "./SecretCard";

beforeAll(async () => {
  await ensureNamespaces(["secrets"]);
});

function item(
  overrides: Partial<SecretRequest> = {},
  status: SecretRequestItem["status"] = "pending",
  withUrl = true,
) {
  const request: SecretRequest = {
    request_id: "sr_1",
    label: "Deploy token",
    reason: "The deploy script needs it.",
    url: "https://example.com/tokens",
    fields: [{ name: "value", label: "Deploy token", secret: true }],
    delivery: "file",
    created_at: "2026-12-14T10:00:00.000Z",
    expires_at: "2026-12-14T10:10:00.000Z",
    ...overrides,
  };
  if (!withUrl) delete request.url;
  return { kind: "secret_request" as const, itemId: "secret:sr_1", request, status };
}

afterEach(() => {
  cleanup();
  sent.requests.length = 0;
  sent.fail = null;
});

describe("SecretCard (ADR-151)", () => {
  it("masks the value, saves it in one request and keeps it out of the store", async () => {
    render(<SecretCard item={item()} threadId="th_1" />);
    const input = (await screen.findByLabelText(
      "Deploy token",
      { selector: "input" },
      { timeout: 5000 },
    )) as HTMLInputElement;
    expect(input.type).toBe("password");
    expect(input.getAttribute("autocomplete")).toBe("new-password");
    expect(screen.getByRole("heading", { name: "Deploy token" })).toBeTruthy();
    expect(screen.getByText("The deploy script needs it.")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Open example.com" })).toBeTruthy();

    const save = screen.getByRole("button", { name: "Save securely" }) as HTMLButtonElement;
    // It says what is missing, and a press sends nothing.
    expect(save.getAttribute("aria-disabled")).toBe("true");
    expect(save.getAttribute("aria-description")).toBeTruthy();
    fireEvent.click(save);
    expect(sent.requests).toHaveLength(0);
    // Built at runtime; never a credential-shaped literal.
    const value = ["tok", "Zq".repeat(10)].join("-");
    fireEvent.change(input, { target: { value } });
    fireEvent.click(screen.getByRole("button", { name: "Show value" }));
    expect(input.type).toBe("text");
    fireEvent.click(save);
    await waitFor(() => expect(sent.requests).toHaveLength(1));
    expect(sent.requests[0]).toEqual({
      type: "answer_secret_request",
      thread_id: "th_1",
      request_id: "sr_1",
      answer: { type: "save", values: { value } },
    });
    await waitFor(() => expect(input.value).toBe(""));
    expect(JSON.stringify(getState())).not.toContain(value);
  });

  it("labels each value of a multi-field card and shows a plain field as text", async () => {
    render(
      <SecretCard
        item={item(
          {
            fields: [
              { name: "email", label: "Email", secret: false },
              { name: "password", label: "Password", secret: true },
            ],
          },
          "pending",
          false,
        )}
        threadId="th_1"
      />,
    );
    const email = (await screen.findByLabelText(
      "Email",
      {},
      { timeout: 5000 },
    )) as HTMLInputElement;
    const password = screen.getByLabelText("Password") as HTMLInputElement;
    expect(email.type).toBe("text");
    expect(password.type).toBe("password");
    expect(screen.queryByRole("button", { name: /^Open / })).toBeNull();
    fireEvent.change(email, { target: { value: "me@example.com" } });
    const save = screen.getByRole("button", { name: "Save securely" }) as HTMLButtonElement;
    expect(save.getAttribute("aria-disabled")).toBe("true");
    fireEvent.change(password, { target: { value: "  " } });
    expect(save.getAttribute("aria-disabled")).toBe("true");
  });

  it("declines, and shows the daemon's refusal in the card", async () => {
    const { ReinRequestError } = await import("@/lib/client/errors");
    sent.fail = new ReinRequestError({
      code: "not_found",
      message: "this secret request is no longer waiting",
      hint: "Ask the agent to request it again if it still needs it.",
    });
    render(<SecretCard item={item()} threadId="th_1" />);
    fireEvent.click(await screen.findByRole("button", { name: "Decline" }, { timeout: 5000 }));
    await waitFor(() => expect(sent.requests[0]).toMatchObject({ answer: { type: "decline" } }));
    expect((await screen.findByRole("alert")).textContent).toContain("no longer waiting");
  });

  it("is one quiet line once it ended", async () => {
    render(<SecretCard item={item({}, "timed_out")} threadId="th_1" />);
    expect(await screen.findByText("No answer in time", {}, { timeout: 5000 })).toBeTruthy();
    expect(screen.getByText("Deploy token")).toBeTruthy();
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(document.querySelector("input")).toBeNull();
  });

  it("reads only the card's own fields, even ones named like object methods", async () => {
    render(
      <SecretCard
        item={item(
          {
            fields: [
              { name: "constructor", label: "Constructor", secret: true },
              { name: "toString", label: "To string", secret: true },
            ],
          },
          "pending",
          false,
        )}
        threadId="th_1"
      />,
    );
    const first = (await screen.findByLabelText(
      "Constructor",
      {},
      { timeout: 5000 },
    )) as HTMLInputElement;
    const second = screen.getByLabelText("To string") as HTMLInputElement;
    // Empty at first: nothing inherited is read as a value.
    expect(first.value).toBe("");
    expect(second.value).toBe("");
    const save = screen.getByRole("button", { name: "Save securely" }) as HTMLButtonElement;
    expect(save.getAttribute("aria-disabled")).toBe("true");
    fireEvent.change(first, { target: { value: "first-value" } });
    fireEvent.change(second, { target: { value: "second-value" } });
    fireEvent.click(save);
    await waitFor(() => expect(sent.requests).toHaveLength(1));
    expect(sent.requests[0]).toMatchObject({
      answer: { type: "save", values: { constructor: "first-value", toString: "second-value" } },
    });
    // Decline works too.
    cleanup();
    render(
      <SecretCard
        item={item({ fields: [{ name: "constructor", label: "Constructor", secret: true }] })}
        threadId="th_1"
      />,
    );
    fireEvent.click(await screen.findByRole("button", { name: "Decline" }, { timeout: 5000 }));
    await waitFor(() => expect(sent.requests[1]).toMatchObject({ answer: { type: "decline" } }));
  });

  it("shows a card saved for offline (no fields) as its line, with no form", async () => {
    render(
      <SecretCard item={item({ fields: [], reason: "" }, "pending", false)} threadId="th_1" />,
    );
    expect(await screen.findByText("Waiting for you", {}, { timeout: 5000 })).toBeTruthy();
    expect(document.querySelector("form")).toBeNull();
  });

  it("says only masked fields are hidden from echoes, naming the plain ones", async () => {
    render(
      <SecretCard
        item={item({
          fields: [
            { name: "email", label: "Email", secret: false },
            { name: "password", label: "Password", secret: true },
          ],
        })}
        threadId="th_1"
      />,
    );
    expect(
      await screen.findByText(/Only masked fields are hidden/, {}, { timeout: 5000 }),
    ).toBeTruthy();
    expect(screen.getByText(/Email can appear as typed/)).toBeTruthy();
    expect(screen.queryByText(/one of these values/)).toBeNull();
  });

  it("promises echo hiding for every value when every field is masked", async () => {
    render(<SecretCard item={item()} threadId="th_1" />);
    expect(
      await screen.findByText(/prints this value \(4 or more characters\)/, {}, { timeout: 5000 }),
    ).toBeTruthy();
    cleanup();
    render(
      <SecretCard
        item={item({
          fields: [
            { name: "user", label: "User", secret: true },
            { name: "password", label: "Password", secret: true },
          ],
        })}
        threadId="th_1"
      />,
    );
    expect(await screen.findByText(/one of these values \(4 or more characters\)/)).toBeTruthy();
  });
});
