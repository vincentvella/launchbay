import type { BaseLayoutProps } from "fumadocs-ui/layouts/shared";

export const repoUrl = "https://github.com/vincentvella/launchbay";
export const releasesUrl = `${repoUrl}/releases`;

export function baseOptions(): BaseLayoutProps {
  return {
    nav: {
      title: (
        <>
          <img src="/icon.png" alt="" width={22} height={22} />
          Launchbay
        </>
      ),
    },
    links: [{ text: "Docs", url: "/docs", active: "nested-url" }],
    githubUrl: repoUrl,
  };
}
