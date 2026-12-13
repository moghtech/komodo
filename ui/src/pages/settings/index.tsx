import { lazy } from "react";
import { SettingsView, useSettingsView, useUser } from "@/lib/hooks";
import { Stack } from "@mantine/core";
import SettingsCoreInfo from "./core-info";
import { MobileFriendlyTabs, Tab } from "mogh_ui";
import SettingsVariables from "./variables";
import SettingsTags from "./tags";
import SettingsProviders from "./providers";
import { ICONS } from "@/lib/icons";
import SettingsOnboardingKeys from "./onboarding";
import SettingsUsers from "./users";
import SettingsLogin from "./login";
import SettingsSupporter from "./supporter";
import { Heart } from "lucide-react";

const Resources = lazy(() => import("@/pages/resources"));

export default function Settings() {
  const user = useUser().data;
  const admin = !!user?.admin;
  // Login providers and trusted issuers are managed by super admins,
  // who may lack admin (eg. created with the CLI).
  const loginAccess = admin || !!user?.super_admin;
  // The supporter key is managed by super admins.
  const superAdmin = !!user?.super_admin;
  const [view, setView] = useSettingsView();
  // Providers, Users, Login and Onboarding are built on admin only
  // apis, so they are hidden from non admins. Login is also shown to
  // super admins.
  const tabs: (Tab & { value: SettingsView })[] = [
    {
      value: "Variables",
      content: <SettingsVariables />,
      icon: ICONS.Variable,
    },
    {
      value: "Tags",
      content: <SettingsTags />,
      icon: ICONS.Tag,
    },
    {
      value: "Builders",
      content: <Resources _type="Builder" />,
      icon: ICONS.Builder,
    },
    {
      value: "Alerters",
      content: <Resources _type="Alerter" />,
      icon: ICONS.Alerter,
    },
    {
      value: "Providers",
      content: <SettingsProviders />,
      icon: ICONS.Provider,
      hidden: !admin,
    },
    {
      value: "Users",
      content: <SettingsUsers />,
      icon: ICONS.User,
      hidden: !admin,
    },
    {
      value: "Login",
      content: <SettingsLogin />,
      icon: ICONS.Login,
      hidden: !loginAccess,
    },
    {
      value: "Onboard",
      content: <SettingsOnboardingKeys />,
      icon: ICONS.OnboardingKey,
      hidden: !admin,
    },
    {
      value: "Supporter",
      content: <SettingsSupporter />,
      icon: Heart,
      hidden: !superAdmin,
    },
  ];
  // The stored view is per browser, not per user, and outlives losing
  // admin. The tabs render the content of whatever value they are given,
  // hidden or not, so only give them a tab this user can see (by the
  // same `hidden` flags as above).
  const currentView: SettingsView = tabs.some(
    (tab) => tab.value === view && !tab.hidden,
  )
    ? view
    : "Variables";
  return (
    <Stack gap="xl" mb="50vh">
      <SettingsCoreInfo />
      <MobileFriendlyTabs
        value={currentView}
        onValueChange={(value) => setView(value as SettingsView)}
        tabsProps={{ color: "green" }}
        tabs={tabs}
      />
    </Stack>
  );
}
