// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";
import { installPopupStubs } from "@/test/popups";
import { AttachMenu, offersCamera } from "./AttachMenu";

await ensureNamespaces(["composer"]);
beforeAll(installPopupStubs);

function shell(userAgent: string): void {
  (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {
    invoke: vi.fn(),
    transformCallback: () => 1,
  };
  vi.stubGlobal("navigator", { ...navigator, userAgent });
}

afterEach(() => {
  cleanup();
  delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
  vi.unstubAllGlobals();
});

describe("attaching on Android", () => {
  it("offers the camera only in the Android app", () => {
    expect(offersCamera()).toBe(false);
    shell("Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)");
    expect(offersCamera()).toBe(false);
    shell("Mozilla/5.0 (Linux; Android 16) AppleWebKit");
    expect(offersCamera()).toBe(true);
  });

  it("opens the picker, or an input that asks for the camera", async () => {
    const onFiles = vi.fn();
    const onPhoto = vi.fn();
    render(
      <AttachMenu
        label="Attach files"
        className=""
        disabled={false}
        onFiles={onFiles}
        onPhoto={onPhoto}
      >
        +
      </AttachMenu>,
    );
    const camera = screen.getByLabelText<HTMLInputElement>("Take photo");
    expect(camera.getAttribute("capture")).toBe("environment");
    expect(camera.accept).toBe("image/*");
    const click = vi.spyOn(camera, "click").mockImplementation(() => undefined);

    fireEvent.click(screen.getByRole("button", { name: "Attach files" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Take photo" }));
    expect(click).toHaveBeenCalledTimes(1);
    expect(onFiles).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole("button", { name: "Attach files" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Photos and files" }));
    expect(onFiles).toHaveBeenCalledTimes(1);

    const photo = new File(["x"], "JPEG_1.jpg", { type: "image/jpeg" });
    fireEvent.change(camera, { target: { files: [photo] } });
    expect(onPhoto.mock.calls[0]?.[0]?.[0]).toBe(photo);
  });
});
