import { clearLocalDrafts, userAvatar } from "@/lib/utils";
import { AccountInfo, AccountsMenu } from "mogh_ui";
import { useRead, useUser } from "@/lib/hooks";

/**
 * The account menu (mogh_ui's `AccountsMenu`): switch between the
 * signed in users, add one, sign them out. The drafts of the users
 * signed out here are cleared, the other users keep theirs.
 */
export default function UserDropdown() {
  const user = useUser().data;
  const id = user?._id?.$oid;
  return (
    <AccountsMenu
      user={
        user && id
          ? { id, username: user.username, avatar: userAvatar(user) }
          : undefined
      }
      useAccountInfo={useAccountInfo}
      onSignOut={(userIds) => clearLocalDrafts({ userIds })}
    />
  );
}

/** How the menu shows another signed in user. */
function useAccountInfo(userId: string): AccountInfo | undefined {
  const { data } = useRead(
    "GetUsername",
    { user_id: userId },
    { enabled: !!userId },
  );
  return data && { username: data.username, avatar: data.avatar };
}
