import type { ClientRequest, ForgeArtifact, ResponseBody } from "@/gen";

const HOUR = 3_600_000;
const at = (offset: number) => new Date(Date.now() + offset).toISOString();

/** What the demo's one readable artifact holds. */
const FILES: Record<string, string> = {
  "index.html": `<!doctype html><title>Coverage</title><link rel="stylesheet" href="style.css">
<h1>Coverage</h1><p id="total">84.2% of statements</p>
<table><tr><th>File</th><th>Covered</th></tr><tr><td>pool.ts</td><td>91%</td></tr><tr><td>session.ts</td><td>77%</td></tr></table>`,
  "session.ts.html": `<!doctype html><link rel="stylesheet" href="style.css"><h1>session.ts</h1><pre>12 lines are not covered.</pre>`,
  "style.css":
    "body{font:14px system-ui;margin:24px;color:#1c1c1c}td,th{padding:4px 16px 4px 0;text-align:left}",
};

function artifacts(): ForgeArtifact[] {
  const base = { source: "CI", web_url: null, created_at: at(-HOUR), expired: false };
  return [
    {
      ...base,
      artifact_id: "9001",
      name: "coverage-report",
      size_bytes: 1_240,
      expires_at: at(24 * 30 * HOUR),
    },
    {
      ...base,
      artifact_id: "9000",
      name: "test-results",
      size_bytes: 48_200,
      expires_at: at(-HOUR),
      expired: true,
    },
  ];
}

/** The demo's CI artifacts, or `null` for any other request. */
export function mockPrArtifacts(request: ClientRequest): ResponseBody | null {
  switch (request.type) {
    case "forge_list_pr_artifacts":
      return {
        type: "forge_pr_artifacts",
        artifacts: {
          repo: request.repo,
          number: request.number,
          revision: request.revision ?? "",
          artifacts: artifacts(),
          truncated: false,
        },
      };
    case "forge_open_pr_artifact": {
      const entries = Object.entries(FILES).map(([path, text]) => ({
        path,
        size_bytes: text.length,
        previewable: path.endsWith(".html"),
      }));
      return {
        type: "forge_pr_artifact_contents",
        contents: { artifact_id: request.artifact_id, entries, total: entries.length },
      };
    }
    case "forge_read_pr_artifact": {
      const text = FILES[request.path] ?? "";
      return {
        type: "forge_pr_artifact_chunk",
        chunk: {
          path: request.path,
          size_bytes: text.length,
          offset: 0,
          data_base64: btoa(text),
          next_offset: null,
        },
      };
    }
    default:
      return null;
  }
}
