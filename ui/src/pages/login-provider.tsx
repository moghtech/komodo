import { useSetTitle, useSettingsView, useUser } from "@/lib/hooks";
import {
  LoginProviderPage,
  PageGuard,
  useExternalLoginProviders,
} from "mogh_ui";
import { useParams } from "react-router-dom";
import { useEffect } from "react";
import LoginRecordsTable from "@/components/login-records/table";

/**
 * One external login provider, managed over the auth api (super admin
 * only). The page is mogh_ui's, with the logins through it listed below.
 */
export default function LoginProvider() {
  const superAdmin = !!useUser().data?.super_admin;
  return (
    <PageGuard
      error={
        !superAdmin ? "This page is only for super admin users." : undefined
      }
    >
      <ProviderPage />
    </PageGuard>
  );
}

function ProviderPage() {
  const id = useParams().id as string;
  // The back button leads to the Settings Login tab.
  const [, setSettingsView] = useSettingsView();
  useEffect(() => setSettingsView("Login"), [setSettingsView]);
  const name = useExternalLoginProviders().data?.find(
    (item) => item.provider.id === id,
  )?.provider.name;
  useSetTitle(name ? `${name} | Login Provider` : "Login Provider");
  return (
    <LoginProviderPage id={id} backTo="/settings">
      <LoginRecordsTable providerId={id} />
    </LoginProviderPage>
  );
}
