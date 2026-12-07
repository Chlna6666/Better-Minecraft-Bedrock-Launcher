package org.bmcbl.android;

import android.app.Activity;
import android.content.ActivityNotFoundException;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.content.pm.ResolveInfo;
import android.net.Uri;
import android.os.Bundle;
import java.net.URI;
import java.net.URISyntaxException;
import java.util.ArrayList;
import java.util.Locale;

/** Browser-owned presentation of the Microsoft device verification page; no OAuth redirect. */
final class AuthBrowser {
    private static final String CUSTOM_TABS_SERVICE =
            "android.support.customtabs.action.CustomTabsService";
    private static final String SESSION = "android.support.customtabs.extra.SESSION";
    private static final String TITLE = "android.support.customtabs.extra.TITLE_VISIBILITY";

    private AuthBrowser() {}

    static boolean isDeviceVerificationPage(String url) {
        try {
            URI uri = new URI(url);
            String host = uri.getHost();
            if (!"https".equalsIgnoreCase(uri.getScheme()) || host == null || uri.getPort() != -1
                    || uri.getRawUserInfo() != null || uri.getRawFragment() != null) return false;
            String path = uri.getRawPath();
            String query = uri.getRawQuery();
            switch (host.toLowerCase(Locale.ROOT)) {
                case "microsoft.com":
                case "www.microsoft.com":
                    return "/devicelogin".equals(path) && query == null;
                case "aka.ms":
                    return "/remoteconnect".equals(path) && query == null;
                case "login.live.com":
                    return "/oauth20_remoteconnect.srf".equals(path)
                            && (query == null || query.matches("otc=[^&]+"));
                default:
                    return false;
            }
        } catch (URISyntaxException error) {
            return false;
        }
    }

    static boolean openTab(Activity activity, Uri url) {
        PackageManager pm = activity.getPackageManager();
        // Resolve a generic HTTPS URL to respect the user's default browser,
        // rather than resolving a Microsoft App Link to a native app.
        Intent generic = new Intent(Intent.ACTION_VIEW, Uri.parse("https://example.com/"))
                .addCategory(Intent.CATEGORY_BROWSABLE);
        ResolveInfo browser = pm.resolveActivity(generic, PackageManager.MATCH_DEFAULT_ONLY);
        String preferred = browser != null && browser.activityInfo != null
                ? browser.activityInfo.packageName : null;
        Intent launch;
        if (preferred != null && !"android".equals(preferred)) {
            if (pm.resolveService(new Intent(CUSTOM_TABS_SERVICE).setPackage(preferred), 0) == null) {
                return false;
            }
            launch = tabIntent(url, preferred);
        } else {
            // When no default was set, offer only actual browsers supporting Custom Tabs.
            ArrayList<Intent> tabs = new ArrayList<>();
            for (ResolveInfo entry : pm.queryIntentServices(new Intent(CUSTOM_TABS_SERVICE), 0)) {
                if (entry.serviceInfo == null) continue;
                String provider = entry.serviceInfo.packageName;
                if (pm.resolveActivity(new Intent(generic).setPackage(provider),
                        PackageManager.MATCH_DEFAULT_ONLY) == null) continue;
                if (tabs.stream().noneMatch(tab -> provider.equals(tab.getPackage()))) {
                    tabs.add(tabIntent(url, provider));
                }
            }
            if (tabs.isEmpty()) return false;
            launch = tabs.remove(0);
            if (!tabs.isEmpty()) {
                launch = Intent.createChooser(launch, null)
                        .putExtra(Intent.EXTRA_INITIAL_INTENTS, tabs.toArray(new Intent[0]));
            }
        }
        try {
            activity.startActivity(launch);
            return true;
        } catch (ActivityNotFoundException | SecurityException error) {
            return false;
        }
    }

    private static Intent tabIntent(Uri url, String provider) {
        Intent tab = new Intent(Intent.ACTION_VIEW, url).setPackage(provider);
        Bundle extras = new Bundle();
        // Match CustomTabsIntent.Builder without a warmup session or a new dependency.
        extras.putBinder(SESSION, null);
        extras.putInt(TITLE, 1);
        return tab.putExtras(extras);
    }
}
