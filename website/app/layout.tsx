import { RootProvider } from "fumadocs-ui/provider/next";
import type { Metadata } from "next";
import "./global.css";

export const metadata: Metadata = {
  metadataBase: new URL("https://launchbay.build"),
  title: {
    default: "Launchbay: a local build and store-upload queue for Expo apps",
    template: "%s | Launchbay",
  },
  description:
    "Build, sign and upload Expo and React Native apps on your own Mac, queued so builds never collide.",
};

export default function Layout({ children }: LayoutProps<"/">) {
  return (
    <html lang="en" suppressHydrationWarning>
      <body className="flex flex-col min-h-screen">
        <RootProvider>{children}</RootProvider>
      </body>
    </html>
  );
}
