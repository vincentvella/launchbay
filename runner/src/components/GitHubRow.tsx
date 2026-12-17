import { useState } from 'react';

import type { Readiness } from '../api';
import { githubLogin, runShell } from '../api';
import { shellQuote } from '../shell';
import { Button } from './Button';
import { CheckRow } from './CheckRow';

interface Props {
  github: NonNullable<Readiness['github']>;
  onError: (message: string) => void;
  token: string;
}

/**
 * This Mac's GitHub sign-in: once signed in, the apps of that account (and its organizations) on
 * the queue are set up here by themselves, private ones included.
 */
export function GitHubRow({ github, onError, token }: Props) {
  const [starting, setStarting] = useState(false);
  const waiting = github.signing_in && 'Ok' in github.signing_in ? github.signing_in.Ok : null;
  const failed = github.signing_in && 'Err' in github.signing_in ? github.signing_in.Err : null;

  async function signIn(): Promise<void> {
    setStarting(true);
    try {
      const { url } = await githubLogin(token);
      await runShell(`open ${shellQuote(url)}`);
    } catch (e) {
      onError(e instanceof Error ? e.message : String(e));
    } finally {
      setStarting(false);
    }
  }

  if (github.login) {
    return <CheckRow detail="Your apps on the queue are set up here by themselves" label={`GitHub: ${github.login}`} ok />;
  }
  if (!github.gh) {
    return <CheckRow detail="Install the build tools above first; they include the GitHub CLI" label="GitHub" ok={false} />;
  }
  if (waiting) {
    return (
      <CheckRow
        action={<Button label="Open GitHub" onPress={() => runShell(`open ${shellQuote(waiting.url)}`)} />}
        detail={`Enter ${waiting.code} at github.com/login/device and approve. This updates when you're done.`}
        label="GitHub: signing in"
        ok={false}
      />
    );
  }
  return (
    <CheckRow
      action={<Button disabled={starting} label={starting ? '…' : 'Sign in'} onPress={signIn} primary />}
      detail={failed ? `Sign-in didn't finish: ${failed}` : 'Sign in so this Mac sets up your apps by itself, private repos included'}
      label="GitHub"
      ok={false}
    />
  );
}
