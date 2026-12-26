/**
 * The mode ids the new-thread picker reads, with the same probe/cache fallback
 * as the model list.
 */
export function acpModeChoices(
  probe: { modes: { id: string }[] } | undefined,
  probeFailed: boolean,
  cached: { id: string }[] | undefined,
): string[] {
  if (probe && !probeFailed) return probe.modes.map((mode) => mode.id);
  return (cached ?? []).map((mode) => mode.id);
}

/**
 * The thinking levels the new-thread picker reads for a configured agent, with
 * the same probe/cache fallback as the model list.
 */
export function acpEffortChoices(
  probe: { efforts?: string[] } | undefined,
  probeFailed: boolean,
  cached: string[] | undefined,
): string[] {
  const levels = probe && !probeFailed ? (probe.efforts ?? []) : (cached ?? []);
  return levels.map((level) => level.trim()).filter((level) => level !== "");
}

/**
 * The model ids the new-thread picker offers for a configured agent.
 *
 * A probe that ran successfully is the fresh answer. A failed probe (a rejected
 * request, an answer that carries `error`, or a device that may not probe at
 * all) falls back to the last successful result the daemon stored in the list,
 * so the picker is never emptied by a failure that says nothing about the
 * models the agent advertises.
 */
export function acpModelChoices(
  probe: { models: { id: string }[] } | undefined,
  probeFailed: boolean,
  cached: { id: string }[] | undefined,
): string[] {
  if (probe && !probeFailed) return probe.models.map((model) => model.id);
  return (cached ?? []).map((model) => model.id);
}
