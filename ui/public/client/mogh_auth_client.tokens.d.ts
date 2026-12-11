export declare const extractUserIdFromJwt: (jwt: string) => string | undefined;
export type LoginToken = {
    user_id: string;
    jwt: string;
};
/**
 * The login tokens of the signed in users, kept in `localStorage` (or
 * in the page's memory where that is unavailable).
 */
export type LoginTokensStore = {
    /** The token of this tab's current user, or `""` when signed out. */
    jwt: () => string;
    /** The signed in users, this tab's current one first. */
    accounts: () => Array<LoginToken>;
    /**
     * Add (or replace) the token's user, and make it the current one
     * of this tab, and of the tabs opened next.
     */
    add_and_change: (jwt: string) => void;
    /**
     * Sign out a user, in every tab. When it is this tab's current one,
     * another signed in user (if any) becomes current here. Other tabs
     * with that user are signed out.
     */
    remove: (user_id: string) => void;
    /** Sign out every user, in every tab. */
    remove_all: () => void;
    /**
     * Make another signed in user the current one of this tab, and of
     * the tabs opened next.
     */
    change: (to_id: string) => void;
    /**
     * Call `listener` after the login tokens change, in this tab or in
     * another one (the browser's `storage` event), and after a token is
     * refused in this tab (`refuse`). When this tab's user signs out in
     * another tab, `jwt()` gives `""` from then on: use it to show the
     * login page and drop the data cached for the user. Another tab's
     * change is notified when its `storage` event arrives, even when this
     * tab already read it (eg. `jwt()` in a render). Returns the function
     * to unsubscribe.
     *
     * Fits React's `useSyncExternalStore(store.subscribe, store.jwt)`,
     * and `store.sendableJwt` alike.
     */
    subscribe: (listener: () => void) => () => void;
    /**
     * Note that the server refused `jwt`: it answered a request made with
     * it as a session which is over (see `isTokenRefusal`). Every request
     * with a token the server refuses counts against its per IP auth rate
     * limit, which logging in shares, so a refused token is never sent
     * again, by any caller using this store, until the page is reloaded:
     * `sendableJwt()` gives `""` while it is this tab's token. A new login
     * gives a new token, which is sent. Calls the `subscribeRefusals` (and
     * `subscribe`) listeners when `jwt` wasn't refused yet.
     */
    refuse: (jwt: string) => void;
    /** Whether the server refused `jwt` (`refuse`), in this tab. */
    isRefused: (jwt: string) => boolean;
    /**
     * The token to send: this tab's token (`jwt()`) unless the server
     * refused it (`refuse`), otherwise `""`.
     */
    sendableJwt: () => string;
    /**
     * Call `listener` after the server refused a token, in this tab
     * (`refuse`), eg. to send the user to the login page. Returns the
     * function to unsubscribe.
     */
    subscribeRefusals: (listener: () => void) => () => void;
};
/**
 * Keep the login tokens in `localStorage` under `key`.
 *
 * The stored tokens are shared by every tab of the origin: a login or
 * logout in one tab applies to all of them. Each call reads the latest
 * stored value and each change is applied onto it, so tabs never undo
 * each other's changes.
 *
 * The current user is kept per tab (per store). A tab starts with the
 * user chosen last in any tab, and only its own `add_and_change`,
 * `change` and `remove` change it: signing in another user or
 * switching the user in one tab leaves the other tabs with their user.
 * So a tab never starts sending the token of another user than the one
 * it shows. When a tab's user signs out in another tab, the tab is
 * signed out (`jwt()` gives `""`), use `subscribe` to react to that.
 *
 * Every app on the same origin (eg. several apps behind one host with
 * path routing, or on `localhost` in development) shares the default
 * key, and so one token list and the user chosen last. Such apps
 * should each pass their own `key`. Create one store per key, eg. at
 * module level. Apps using the auth pages and hooks of `mogh_ui` can't:
 * those always use the default `LOGIN_TOKENS`.
 *
 * Where `localStorage` is unavailable (in node, or in a browser
 * blocking site data for the origin, which throws on reading it), the
 * tokens are kept in the page's memory instead, shared by its stores
 * like `localStorage` would be: a login then lasts until the page is
 * closed or reloaded, and other tabs don't see it. A blocked
 * `localStorage` is warned about once.
 *
 * The storage is first read when the store is first used, not when it
 * is created: importing the package (eg. for the client, in node,
 * where reading `localStorage` warns) touches no storage.
 *
 * The tokens the server refused (`refuse`) are kept by the store, in
 * this tab: every caller using the store (the app's client, the auth
 * and supporter hooks of `mogh_ui`) stops sending a token once any of
 * them saw it refused.
 */
export declare function createLoginTokens(options?: {
    /** The `localStorage` key. Default: `mogh-auth-tokens-v1`. */
    key?: string;
}): LoginTokensStore;
/**
 * Whether a failed request means the server refused the token it was
 * sent with, which then isn't to be sent again
 * (`LoginTokensStore.refuse`): a status of `refusedOn` answered by the
 * server itself (`RequestError.server`), not by a proxy or an auth
 * gateway in front of it, whose `401` / `403` says nothing about the
 * token.
 *
 * The default, `[401]`, is a token the server doesn't take: expired,
 * invalidated, or its user deleted. Pass `[401, 403]` for a request
 * whose `403` also means that the session is over (eg. `GetUserId`, or
 * an app's `GetUser`: a disabled user), rather than that the user lacks
 * a permission. Takes anything that was caught: it never throws, and
 * is `false` for any other value.
 */
export declare function isTokenRefusal(e: unknown, refusedOn?: readonly number[]): boolean;
/**
 * The login tokens kept in `localStorage`, under `mogh-auth-tokens-v1`,
 * or in the page's memory where that is unavailable. See
 * `createLoginTokens`.
 */
export declare const LOGIN_TOKENS: LoginTokensStore;
//# sourceMappingURL=tokens.d.ts.map