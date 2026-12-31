import posthog from "posthog-js";

// Counts page views and errors with PostHog, on the real site only, so previews, development and forks send nothing.
// No cookies and nothing stored: someone who comes back counts as a new visitor.
if (location.hostname === "launchbay.build") {
  posthog.init("phc_nZMr2xBexYCPYKYgTDD6ouzwp8k9P7HaB3vf4mw2dbNh", {
    api_host: "https://us.i.posthog.com",
    persistence: "memory",
    person_profiles: "never",
    respect_dnt: true,
    capture_pageview: "history_change",
    capture_exceptions: true,
    autocapture: false,
    capture_dead_clicks: false,
    capture_heatmaps: false,
    capture_performance: false,
    disable_session_recording: true,
    disable_surveys: true,
    advanced_disable_flags: true,
    // Addresses go without what follows a "?" or "#".
    before_send: (event) => {
      if (event) {
        for (const [key, value] of Object.entries(event.properties)) {
          if (typeof value === "string" && /^https?:/.test(value)) {
            event.properties[key] = value.split(/[?#]/)[0];
          }
        }
        event.properties.app = "launchbay-site";
        event.properties.$geoip_disable = true; // PostHog would look up a town from the IP address
      }
      return event;
    },
  });
}
