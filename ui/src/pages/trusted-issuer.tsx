import { useRead, useSetTitle, useSettingsView, useUser } from "@/lib/hooks";
import { PageGuard, TrustedIssuerPage, useTrustedIssuers } from "mogh_ui";
import { useParams } from "react-router-dom";
import { useEffect } from "react";
import LoginRecordsTable from "@/components/login-records/table";

/**
 * One trusted issuer (workload identity), managed over the auth api
 * (super admin only). The page is mogh_ui's, with the logins of the
 * issuer's workloads listed below.
 */
export default function TrustedIssuer() {
  const superAdmin = !!useUser().data?.super_admin;
  return (
    <PageGuard
      error={
        !superAdmin ? "This page is only for super admin users." : undefined
      }
    >
      <IssuerPage />
    </PageGuard>
  );
}

function IssuerPage() {
  const id = useParams().id as string;
  // The back button leads to the Settings Login tab.
  const [, setSettingsView] = useSettingsView();
  useEffect(() => setSettingsView("Login"), [setSettingsView]);
  const groups = useRead("ListUserGroups", {}).data;
  const name = useTrustedIssuers().data?.find((item) => item.issuer.id === id)
    ?.issuer.name;
  useSetTitle(name ? `${name} | Trusted Issuer` : "Trusted Issuer");
  return (
    <TrustedIssuerPage
      id={id}
      backTo="/settings"
      groupOptions={groups?.map((group) => group.name) ?? []}
      // Core refuses the TokenReview key source, and hands a stored one
      // (only a development database can hold one) out disabled: the
      // page shows it as stored, with a notice to move it off.
      tokenReview={false}
    >
      <LoginRecordsTable issuerId={id} />
    </TrustedIssuerPage>
  );
}
