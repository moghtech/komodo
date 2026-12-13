import { lazy } from "react";
import {
  BrowserRouter,
  Navigate,
  Outlet,
  Route,
  Routes,
  useLocation,
} from "react-router-dom";
import { Center, Loader, Stack, Text } from "@mantine/core";
import { LoadingScreen, useAuthState, useResetOnUserChange } from "mogh_ui";
import { type RequestError } from "komodo_client";
import { isRefusedToken, sendableJwt, useJwt, useUser } from "@/lib/hooks";
import App from "@/app";
import { useTranslation } from "react-i18next";

const Login = lazy(() => import("@/pages/login"));
const UserDisabled = lazy(() => import("@/pages/user-disabled"));
const Settings = lazy(() => import("@/pages/settings"));
const Updates = lazy(() => import("@/pages/updates"));
const Update = lazy(() => import("@/pages/update"));
const Alerts = lazy(() => import("@/pages/alerts"));
const Alert = lazy(() => import("@/pages/alert"));
const Dashboard = lazy(() => import("@/pages/dashboard"));
const Resources = lazy(() => import("@/pages/resources"));
const Resource = lazy(() => import("@/pages/resource"));
const Profile = lazy(() => import("@/pages/profile"));
const User = lazy(() => import("@/pages/user"));
const UserGroup = lazy(() => import("@/pages/user-group"));
const LoginProvider = lazy(() => import("@/pages/login-provider"));
const TrustedIssuer = lazy(() => import("@/pages/trusted-issuer"));
const Schedules = lazy(() => import("@/pages/schedules"));
const Stats = lazy(() => import("@/pages/stats"));
const Terminals = lazy(() => import("@/pages/terminals"));
const Terminal = lazy(() => import("@/pages/terminal"));
const Containers = lazy(() => import("@/pages/containers"));
const Container = lazy(() => import("@/pages/docker/container"));
const Image = lazy(() => import("@/pages/docker/image"));
const Network = lazy(() => import("@/pages/docker/network"));
const Volume = lazy(() => import("@/pages/docker/volume"));
const StackService = lazy(() => import("@/pages/stack-service"));
const SwarmNode = lazy(() => import("@/pages/swarm/node"));
const SwarmStack = lazy(() => import("@/pages/swarm/stack"));
const SwarmService = lazy(() => import("@/pages/swarm/service"));
const SwarmTask = lazy(() => import("@/pages/swarm/task"));
const SwarmConfig = lazy(() => import("@/pages/swarm/config"));
const SwarmSecret = lazy(() => import("@/pages/swarm/secret"));

export const Router = () => {
  // Drop the previous user's cached data when this tab's user changes,
  // also on a sign out in another tab.
  useResetOnUserChange();
  // Handle exchange token loop to avoid showing login flash
  const { jwt_redeem_ready, passkey_pending, totp } = useAuthState();

  if (jwt_redeem_ready) {
    return <LoadingScreen />;
  }

  if (passkey_pending || totp) {
    return <Login passkeyIsPending={passkey_pending} totpIsPending={totp} />;
  }

  return (
    <BrowserRouter>
      <Routes>
        <Route path="login" element={<Login />} />
        <Route element={<RequireAuth />}>
          <Route path="/" element={<App />}>
            <Route path="" element={<Dashboard />} />
            <Route path="containers" element={<Containers />} />
            <Route path="terminals" element={<Terminals />} />
            <Route path="stats" element={<Stats />} />
            <Route path="schedules" element={<Schedules />} />
            <Route path="profile" element={<Profile />} />
            <Route path="settings" element={<Settings />} />
            <Route
              path="settings/login-providers/:id"
              element={<LoginProvider />}
            />
            <Route
              path="settings/trusted-issuers/:id"
              element={<TrustedIssuer />}
            />
            <Route path="user-groups/:id" element={<UserGroup />} />
            <Route path="users/:id" element={<User />} />
            <Route path="updates">
              <Route path="" element={<Updates />} />
              <Route path=":id" element={<Update />} />
            </Route>
            <Route path="alerts">
              <Route path="" element={<Alerts />} />
              <Route path=":id" element={<Alert />} />
            </Route>
            <Route path=":type">
              <Route path="" element={<Resources />} />
              <Route path=":id" element={<Resource />} />

              {/* Stack Service */}
              <Route path=":id/service/:service" element={<StackService />} />

              {/* Docker Resource */}
              <Route path=":id/container/:container" element={<Container />} />
              <Route path=":id/network/:network" element={<Network />} />
              <Route path=":id/image/:image" element={<Image />} />
              <Route path=":id/volume/:volume" element={<Volume />} />

              {/* Swarm Resource */}
              <Route path=":id/swarm-node/:node" element={<SwarmNode />} />
              <Route path=":id/swarm-stack/:stack" element={<SwarmStack />} />
              <Route
                path=":id/swarm-service/:service"
                element={<SwarmService />}
              />
              <Route path=":id/swarm-task/:task" element={<SwarmTask />} />
              <Route
                path=":id/swarm-config/:config"
                element={<SwarmConfig />}
              />
              <Route
                path=":id/swarm-secret/:secret"
                element={<SwarmSecret />}
              />

              {/* Terminal Pages */}
              <Route path=":id/terminal/:terminal" element={<Terminal />} />
              <Route
                path=":id/service/:service/terminal/:terminal"
                element={<Terminal />}
              />
              <Route
                path=":id/container/:container/terminal/:terminal"
                element={<Terminal />}
              />
            </Route>
          </Route>
        </Route>
      </Routes>
    </BrowserRouter>
  );
};

const RequireAuth = () => {
  const { data: user, error, failureCount, failureReason } = useUser();
  // Reactive: a sign out in another tab leaves at once.
  const jwt = useJwt();
  const location = useLocation();

  // Only a token Core refused (401 / 403) needs logging in again.
  // It isn't sent again (see `useUser`).
  if (!sendableJwt(jwt) || isRefusedToken(error)) {
    // Back to the same url after logging in, fragment included
    // (eg. the filters kept there), like mogh_ui's reauthentication.
    const backto = location.pathname + location.search + location.hash;
    if (backto === "/") {
      return <Navigate to="/login" replace />;
    }
    return (
      <Navigate to={`/login?backto=${encodeURIComponent(backto)}`} replace />
    );
  }

  // Any other failure isn't a login issue (eg. Core restarting behind
  // a proxy, which answers 502 / 503 / 504 meanwhile, or the network):
  // `useUser` retries until Core answers, wait for it. A user already
  // loaded stays on the page through a single failure (the next try
  // is 2s later), so a blip doesn't unmount it.
  const failure = failureReason ?? error;
  if (!user || (failure && failureCount >= 2)) {
    return <WaitingForCore failure={failure} />;
  }

  if (!user.enabled) {
    return <UserDisabled />;
  }

  return <Outlet />;
};

/** The longest part of Core's (or a proxy's) error shown while waiting. */
const MAX_FAILURE_LENGTH = 200;

/** The spinner shown until Core answers, with why it hasn't yet. */
const WaitingForCore = ({ failure }: { failure: unknown }) => {
  const { t } = useTranslation("common");
  if (!failure) return <LoadingScreen />;
  const { status, result } = failure as Partial<RequestError>;
  let detail: string;
  if (status === 1) {
    detail = t("coreUnreachable");
  } else if (typeof result?.error === "string" && result.error) {
    detail =
      result.error.length > MAX_FAILURE_LENGTH
        ? result.error.slice(0, MAX_FAILURE_LENGTH) + "..."
        : result.error;
  } else {
    detail = t("coreNoAnswer");
  }
  return (
    <Center mt="30vh" px="md">
      <Stack align="center" gap="sm" maw={480}>
        <Loader size="xl" />
        <Stack align="center" gap="0">
          <Text fw={500} mt="sm">
            {t("waitingForCore")}
          </Text>
          <Text
            c="dimmed"
            fz="sm"
            ta="center"
            style={{ overflowWrap: "anywhere" }}
          >
            {detail}
          </Text>
        </Stack>
      </Stack>
    </Center>
  );
};
