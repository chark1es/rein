/**
 * Dev only: which computer the mock daemon stands for (ADR-115).
 *
 * With `?mock=1&computers=1` the dev account's computers are connected one by
 * one, each to a mock daemon that answers for its own host alone.
 */
export type MockComputer = {
  /** The mock host it answers for; WSL hosts named after it come along. */
  host: string;
  /** The rein-connect machine id its hello names. */
  machineId: string;
};
