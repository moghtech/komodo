/**
 * Runs the Komodo action `action` (`km run -y action <action>`) for
 * the branch checked out here, passed as `BRANCH=<branch>`, and
 * exits with km's status when it fails.
 *
 * No shell is involved: the branch name is an argument of its own,
 * never part of a command line. Git takes `$(cmd)`, backticks and
 * `${IFS}` in branch names, and `gh pr checkout` names the local
 * branch after the pull request's, which its author picks: inside a
 * `bash -c` string, such a name ran on this machine. The name is
 * also checked before km gets it ([branchError]): Komodo's action
 * hands it on, maybe to a shell of its own.
 */
export const run = async (action: string) => {
  const branch = (
    await output("git", ["rev-parse", "--abbrev-ref", "HEAD"])
  ).trim();
  const error = await branchError(branch);
  if (error) {
    console.error(error);
    Deno.exit(1);
  }
  const status = await new Deno.Command("km", {
    args: ["run", "-y", "action", action, `BRANCH=${branch}`],
    stdin: "inherit",
    stdout: "inherit",
    stderr: "inherit",
  }).spawn().status;
  if (!status.success) {
    Deno.exit(status.code || 1);
  }
};

/**
 * The characters of the branch names this action passes on: what
 * branch names are made of in practice, none a shell gives a meaning
 * to. Git takes far more (`$`, backticks, quotes, `;`).
 */
const BRANCH_CHARACTERS = /^[A-Za-z0-9][A-Za-z0-9._/+-]*$/;

/**
 * Why `branch` is not passed on, or `undefined` when it may be: a
 * detached HEAD is no branch, a name has to be one git takes for a
 * branch (`git check-ref-format --branch`), and of the characters in
 * [BRANCH_CHARACTERS].
 */
export const branchError = async (
  branch: string,
): Promise<string | undefined> => {
  if (branch === "" || branch === "HEAD") {
    return "Not on a branch (detached HEAD): check out the branch to build";
  }
  if (!BRANCH_CHARACTERS.test(branch)) {
    return `The branch name ${
      JSON.stringify(branch)
    } holds characters the build action does not pass on: use letters, digits and . _ / + -`;
  }
  const checked = await new Deno.Command("git", {
    args: ["check-ref-format", "--branch", branch],
    stdout: "null",
    stderr: "null",
  }).output();
  if (!checked.success) {
    return `${JSON.stringify(branch)} is not a valid git branch name`;
  }
  return undefined;
};

/** The standard output of `command` with `args`, which must succeed. */
const output = async (command: string, args: string[]) => {
  const result = await new Deno.Command(command, { args }).output();
  if (!result.success) {
    console.error(new TextDecoder().decode(result.stderr));
    Deno.exit(result.code || 1);
  }
  return new TextDecoder().decode(result.stdout);
};
