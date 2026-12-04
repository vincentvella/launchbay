import Link from "next/link";
import { releasesUrl } from "@/lib/layout.shared";

const FEATURES = [
  {
    title: "A queue, not a terminal tab",
    body: "Builds wait their turn per lane, so one iOS build runs at a time while Android builds run alongside, and scheduled jobs start when you said.",
  },
  {
    title: "Builds like EAS, on your Mac",
    body: "Reads your eas.json, copies the checkout, prebuilds, signs with the profiles and keys already on the machine, and keeps native caches warm.",
  },
  {
    title: "Straight to the stores",
    body: "Uploads to TestFlight and Google Play, promotes between tracks, sends builds to App Review, and edits store listings with every version kept.",
  },
];

export default function Home() {
  return (
    <main className="mx-auto flex w-full max-w-5xl flex-1 flex-col gap-16 px-4 py-16 sm:px-6">
      <section className="flex flex-col items-start gap-6">
        <img src="/icon.png" alt="" width={72} height={72} />
        <h1 className="text-4xl font-semibold tracking-tight sm:text-5xl">
          Build and ship Expo apps from your own Mac.
        </h1>
        <p className="max-w-2xl text-lg text-fd-muted-foreground">
          Launchbay is a local build and store-upload queue for Expo and React
          Native apps: a daemon, a CLI and a desktop app.
        </p>
        <div className="flex flex-wrap gap-3">
          <Link
            href="/docs/install"
            className="rounded-md bg-fd-primary px-4 py-2 font-medium text-fd-primary-foreground"
          >
            Get started
          </Link>
          <a
            href={`${releasesUrl}/latest`}
            className="rounded-md border px-4 py-2 font-medium"
          >
            Download for macOS
          </a>
        </div>
      </section>
      <section className="grid gap-6 sm:grid-cols-3">
        {FEATURES.map((f) => (
          <div key={f.title} className="rounded-lg border bg-fd-card p-5">
            <h2 className="mb-2 font-semibold">{f.title}</h2>
            <p className="text-sm text-fd-muted-foreground">{f.body}</p>
          </div>
        ))}
      </section>
    </main>
  );
}
