// What the Procedure stage editor offers. Core checks every stage
// against the user saving it (bin/core/src/resource/procedure.rs): a
// non admin's save with a Batch execution, a maintenance execution or
// a SendAlert without Alerters fails as a whole (403), so the editor
// doesn't offer them to a non admin.
//
// No `@/` imports: `node --test src/lib/procedure.test.mjs` loads this
// file directly.

/**
 * The executions only an admin may put in a stage: the Batch ones and
 * the maintenance ones. The test checks the list against Core's.
 */
export const ADMIN_ONLY_STAGE_EXECUTIONS: readonly string[] = [
  "BatchRunProcedure",
  "BatchRunAction",
  "BatchRunBuild",
  "BatchDeploy",
  "BatchDestroyDeployment",
  "BatchCloneRepo",
  "BatchPullRepo",
  "BatchBuildRepo",
  "BatchDeployStack",
  "BatchDeployStackIfChanged",
  "BatchPullStack",
  "BatchDestroyStack",
  "ClearRepoCache",
  "BackupCoreDatabase",
  "GlobalAutoUpdate",
  "RotateAllServerKeys",
  "RotateCoreKeys",
  "RotateEncryptionKey",
];

/**
 * The execution types a user may pick for a stage, of `types` (every
 * one the editor knows): without `None`, and for a non admin without
 * [ADMIN_ONLY_STAGE_EXECUTIONS].
 */
export function stageExecutionTypes<T extends string>(
  types: T[],
  admin: boolean,
): T[] {
  return types.filter(
    (type) =>
      type !== "None" && (admin || !ADMIN_ONLY_STAGE_EXECUTIONS.includes(type)),
  );
}

/**
 * Whether Core refuses a SendAlert stage of `user` listing `alerters`:
 * empty, it sends to every Alerter taking Custom alerts, which only an
 * admin may configure.
 */
export function sendAlertAlertersRequired(
  alerters: string[] | undefined,
  admin: boolean,
) {
  return !admin && !alerters?.length;
}
