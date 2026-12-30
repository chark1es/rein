import { readFileSync } from "node:fs";
import { resolve } from "node:path";

/**
 * The app's shared stylesheets for a test that reads their rules. What the
 * first frame draws is in `quiet.css` and `phone.css`; the rest loads with the
 * screens that use it (docs/performance.md), in no fixed order between them.
 */
export const SCREEN_SHEETS = ["viewParts", "conversation", "panels", "pages", "connect"] as const;

/** Where a screen's sheet stops following `quiet.css` and follows `phone.css`. */
const PHONE_PASS = "/* The phone pass: phone.css for the parts above. */";

function read(name: string): string {
  return readFileSync(resolve(__dirname, "../styles", `${name}.css`), "utf8");
}

function halves(name: string): [string, string] {
  const [base, phone, ...more] = read(name).split(PHONE_PASS);
  if (base === undefined || phone === undefined || more.length > 0) {
    // i18n-ignore-next-line: only a test sees it
    throw new Error(`${name}.css needs exactly one "${PHONE_PASS}"`);
  }
  return [base, phone];
}

/** `quiet.css`, then what the screens' sheets add to it. */
export function quietCss(): string {
  return [read("quiet"), ...SCREEN_SHEETS.map((name) => halves(name)[0])].join("\n");
}

/** `phone.css`, then what the screens' sheets add to it. */
export function phoneCss(): string {
  return [read("phone"), ...SCREEN_SHEETS.map((name) => halves(name)[1])].join("\n");
}
