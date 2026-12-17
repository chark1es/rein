// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { useFileDrop } from "@/components/thread/useFileDrop";
import { setWslShellForTests, type WslShell } from "@/lib/platform/wslShell";

function Target({
  name,
  insert,
  attach,
}: {
  name: string;
  insert: (paths: string[]) => void;
  attach: (files: File[]) => void;
}) {
  const { handlers } = useFileDrop(true, attach, { wslDistro: name || null, onDropPaths: insert });
  return (
    <div {...handlers}>
      <textarea aria-label={name} />
    </div>
  );
}

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  setWslShellForTests(null);
  Reflect.deleteProperty(document, "elementFromPoint");
});

it.each([true, false])(
  "routes Explorer folders by position, once, and attaches real empty files (native first %s)",
  (nativeFirst) => {
    vi.useFakeTimers();
    let drop: Parameters<NonNullable<WslShell["onNativeDrop"]>>[0] = vi.fn();
    setWslShellForTests({
      onNativeDrop: (listener) => {
        drop = listener;
        return () => {};
      },
    } as WslShell);
    const attach = vi.fn(),
      insert = vi.fn(),
      other = vi.fn();
    render(
      <>
        <Target name="Ubuntu" attach={attach} insert={insert} />
        <Target name="Debian" attach={attach} insert={other} />
      </>,
    );
    const editor = screen.getByLabelText("Ubuntu");
    document.elementFromPoint = () => editor;
    const native = () =>
      drop(
        [],
        [
          { path: "C:\\Users\\My Project", isDir: true, x: 20, y: 10 },
          { path: "C:\\Users\\.gitkeep", isDir: false, x: 20, y: 10 },
          { path: "C:\\Users\\hello.txt", isDir: false, x: 20, y: 10 },
        ],
      );
    if (nativeFirst) {
      native();
      vi.advanceTimersByTime(100);
    }
    fireEvent.drop(editor, {
      dataTransfer: {
        types: ["Files"],
        files: [
          new File([], "My Project"),
          new File([], ".gitkeep"),
          new File(["hello"], "hello.txt"),
        ],
        getData: () => "",
      },
    });
    if (!nativeFirst) native();
    vi.advanceTimersByTime(500);
    expect(other).not.toHaveBeenCalled();
    expect(insert).toHaveBeenCalledExactlyOnceWith(["'/mnt/c/Users/My Project'"]);
    expect(attach).toHaveBeenCalledExactlyOnceWith([
      expect.objectContaining({ name: ".gitkeep" }),
      expect.objectContaining({ name: "hello.txt", size: 5 }),
    ]);
  },
);

it.each(["file:///C:/My%20Project", "C:\\My Project"])(
  "translates a path dropped onto the textarea (%s)",
  (value) => {
    const insert = vi.fn();
    render(<Target name="Ubuntu" attach={vi.fn()} insert={insert} />);
    const type = value.startsWith("file:") ? "text/uri-list" : "text/plain";
    const claimed = !fireEvent.drop(screen.getByLabelText("Ubuntu"), {
      dataTransfer: { types: [type], getData: (t: string) => (t === type ? value : "") },
    });
    expect(claimed).toBe(true);
    expect(insert).toHaveBeenCalledExactlyOnceWith(["'/mnt/c/My Project'"]);
  },
);

it("inserts translated text at the textarea selection and emits input", () => {
  render(<Target name="Ubuntu" attach={vi.fn()} insert={vi.fn()} />);
  const editor = screen.getByLabelText<HTMLTextAreaElement>("Ubuntu");
  editor.value = "check X now";
  editor.setSelectionRange(6, 7);
  const input = vi.fn();
  editor.addEventListener("input", input);
  fireEvent.drop(editor, {
    dataTransfer: {
      types: ["text/plain"],
      getData: (type: string) => (type === "text/plain" ? "C:\\work" : ""),
    },
  });
  expect(editor.value).toBe("check /mnt/c/work now");
  expect(input).toHaveBeenCalledOnce();
});

it("inserts regular files, empty files and folders when Explorer delivers only a native drop", () => {
  vi.useFakeTimers();
  let drop: Parameters<NonNullable<WslShell["onNativeDrop"]>>[0] = vi.fn();
  setWslShellForTests({
    onNativeDrop(listener) {
      drop = listener;
      return () => {};
    },
  } as WslShell);
  const attach = vi.fn(),
    insert = vi.fn();
  render(<Target name="Ubuntu" attach={attach} insert={insert} />);
  drop(
    [],
    [
      { path: "C:/work/My Project", isDir: true },
      { path: "C:/work/.gitkeep", isDir: false },
      { path: "C:/work/info.txt", isDir: false },
    ],
  );
  vi.advanceTimersByTime(500);
  expect(insert).toHaveBeenCalledExactlyOnceWith([
    "'/mnt/c/work/My Project'",
    "/mnt/c/work/.gitkeep",
    "/mnt/c/work/info.txt",
  ]);
  expect(attach).not.toHaveBeenCalled();
});

it("attaches empty files and folder entries immediately outside WSL even with the native shell", () => {
  vi.useFakeTimers();
  setWslShellForTests({ onNativeDrop: vi.fn() } as unknown as WslShell);
  const attach = vi.fn(),
    insert = vi.fn();
  render(<Target name="" attach={attach} insert={insert} />);
  const files = [new File([], ".gitkeep"), new File([], "folder"), new File(["text"], "file")];
  fireEvent.drop(screen.getByRole("textbox"), { dataTransfer: { types: ["Files"], files } });
  expect(attach).toHaveBeenCalledExactlyOnceWith(files);
  expect(insert).not.toHaveBeenCalled();
});
