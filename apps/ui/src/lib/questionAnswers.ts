import type { ApprovalItem } from "@/lib/store/projection";

/**
 * What a question was answered with, for showing it (ADR-315): one list for
 * each question asked, empty for one left without an answer. `optionId` is the
 * answer as it went to the agent (`ApprovalQuestion`), so a picked suggestion
 * is named by its opaque id there and by its label here.
 */
export function questionAnswers(
  approval: Pick<ApprovalItem, "options" | "questions">,
  optionId: string | null,
): string[][] {
  const questions = approval.questions ?? [];
  if (questions.length === 0) return [readable(optionId, approval.options)];
  const byId = answersById(optionId);
  // A plain text answers every question.
  const named = byId !== null && questions.some(({ id }) => id in byId);
  return questions.map(({ id, options }) => readable(named ? byId[id] : optionId, options));
}

function answersById(optionId: string | null): Record<string, unknown> | null {
  if (!optionId?.startsWith("{")) return null;
  try {
    return JSON.parse(optionId) as Record<string, unknown>;
  } catch {
    return null;
  }
}

function readable(answer: unknown, options: readonly { id?: string; label: string }[]): string[] {
  return (Array.isArray(answer) ? answer : [answer]).flatMap((each: unknown) => {
    if (typeof each !== "string" || !each.trim()) return [];
    return [options.find(({ id }) => id === each)?.label ?? each.trim()];
  });
}
