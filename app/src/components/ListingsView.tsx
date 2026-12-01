import { dialog } from 'basalt-core';
import { useEffect, useState } from 'react';
import { Image, Pressable, ScrollView, Text, TextInput, View } from 'react-native';

import {
  blobUrl,
  hideProject,
  importImage,
  listListings,
  listProjects,
  queueListing,
  queueScreenshots,
  saveListing,
} from '../api';
import type { Job, Listing, Platform } from '../api';
import { describeJob } from '../format';
import { MAX_SCREENSHOTS, SCREENSHOT_SETS, screenshots, withScreenshots } from '../screenshots';
import { Banner } from './Banner';
import { Button } from './Button';
import { ProjectIcon } from './ProjectIcon';
import { ScreenshotSet } from './ScreenshotSet';
import { INPUT, PLACEHOLDER } from './styles';

interface Field {
  key: string;
  label: string;
  limit: number;
  multiline?: boolean;
}

/** The store's own field names (what the daemon stores) and the stores' character limits. */
const FIELDS: Record<Platform, Field[]> = {
  android: [
    { key: 'title', label: 'Title', limit: 30 },
    { key: 'shortDescription', label: 'Short description', limit: 80 },
    { key: 'fullDescription', label: 'Full description', limit: 4000, multiline: true },
    {
      key: 'releaseNotes',
      label: "Release notes (the newest release on the submit profile's track)",
      limit: 500,
      multiline: true,
    },
  ],
  ios: [
    { key: 'name', label: 'Name', limit: 30 },
    { key: 'subtitle', label: 'Subtitle', limit: 30 },
    { key: 'promotionalText', label: 'Promotional text', limit: 170, multiline: true },
    { key: 'description', label: 'Description', limit: 4000, multiline: true },
    { key: 'keywords', label: 'Keywords', limit: 100 },
    { key: 'whatsNew', label: "What's New", limit: 4000, multiline: true },
    { key: 'supportUrl', label: 'Support URL', limit: 255 },
    { key: 'marketingUrl', label: 'Marketing URL', limit: 255 },
    { key: 'privacyPolicyUrl', label: 'Privacy policy URL', limit: 255 },
  ],
};

/** Images per platform; iOS's icon comes from the build, so it's shown but not replaceable. */
const IMAGES: Record<Platform, { editable: boolean; key: string; label: string; wide?: boolean }[]> = {
  android: [
    { editable: true, key: 'icon', label: 'Icon (512×512)' },
    { editable: true, key: 'featureGraphic', label: 'Feature graphic (1024×500)', wide: true },
  ],
  ios: [{ editable: false, key: 'icon', label: 'App Store icon (from the newest build)' }],
};

const SOURCE_LABEL: Record<Listing['source'], string> = {
  edited: 'Edited here',
  pulled: 'Pulled from the store',
  pushed: 'Pushed to the store',
};

type Draft = Pick<Listing, 'fields' | 'images'>;

const same = (a: Record<string, string>, b: Record<string, string>): boolean =>
  JSON.stringify(Object.entries(a).sort()) === JSON.stringify(Object.entries(b).sort());

function errorMessage(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

function appName(project: string): string {
  return project.split('/').pop() ?? project;
}

/** Whether this is the daemon's error for an app folder that's gone (`project "<path>": No such file…`). */
function folderGone(message: string, project: string | null): project is string {
  return !!project && message.includes(`project "${project}": No such file or directory`);
}

/** The daemon's message for a folder that's gone is a raw OS error; say it plainly instead. */
function friendly(message: string, project: string | null): string {
  return folderGone(message, project) ? `${appName(project)}'s folder no longer exists (${project}).` : message;
}

function when(unix: number): string {
  return new Date(unix * 1000).toLocaleString();
}

interface Props {
  jobs: Job[];
  token: string;
}

/** Pull an app's store listing, edit it per locale, and push the edits back, with every version kept. */
export function ListingsView({ jobs, token }: Props) {
  // Apps with jobs or listings whose folders still exist, newest first, plus any folder chosen here.
  const [known, setKnown] = useState<string[]>([]);
  const newestJob = jobs[0]?.id ?? 0;
  const [chosen, setChosen] = useState<string | null>(null);
  const project = chosen ?? known[0] ?? null;
  const projects = chosen && !known.includes(chosen) ? [chosen, ...known] : known;
  const [platform, setPlatform] = useState<Platform>('ios');
  const [listings, setListings] = useState<Listing[]>([]);
  const [locale, setLocale] = useState<string | null>(null);
  const [newLocale, setNewLocale] = useState('');
  // Unsaved edits per app, platform and locale; a locale without one shows its newest snapshot.
  const [drafts, setDrafts] = useState<Record<string, Draft>>({});
  const [error, setError] = useState<string | null>(null);

  const [reloads, setReloads] = useState(0);
  const [projectReloads, setProjectReloads] = useState(0);

  useEffect(() => {
    let stale = false;
    listProjects(token).then(
      (p) => !stale && setKnown(p),
      (e: unknown) => !stale && setError(errorMessage(e)),
    );
    return () => {
      stale = true;
    };
  }, [newestJob, projectReloads, token]);

  // This app's pull, push and screenshot jobs on this platform, newest first; the list reloads whenever one
  // changes state.
  const listingJobs = jobs.filter(
    (j) =>
      (j.cmd[1] === 'run-listing' || j.cmd[1] === 'run-screenshots') &&
      j.cwd === project &&
      j.cmd[j.cmd.indexOf('--platform') + 1] === platform,
  );
  const lastJob = listingJobs[0] ?? null;
  const jobsKey = listingJobs.map((j) => `${j.id}:${j.status}`).join();
  useEffect(() => {
    if (!project) {
      return;
    }
    let stale = false;
    listListings(token, project, platform).then(
      (l) => !stale && (setListings(l), setError(null)),
      (e: unknown) => !stale && setError(errorMessage(e)),
    );
    return () => {
      stale = true;
    };
  }, [jobsKey, platform, project, reloads, token]);

  const locales = [...new Set(listings.map((l) => l.locale))].sort();
  const key = (loc: string): string => `${project}|${platform}|${loc}`;
  const shownLocale = locale && (locales.includes(locale) || drafts[key(locale)]) ? locale : (locales[0] ?? null);
  const history = listings.filter((l) => l.locale === shownLocale);
  const latest = history[0] ?? null;
  const live = history.find((l) => l.source !== 'edited') ?? null;
  // Locales whose newest snapshot is an edit not yet pushed.
  const pending = locales
    .map((loc) => listings.find((l) => l.locale === loc))
    .filter((l): l is Listing => l?.source === 'edited');

  const current: Draft = (shownLocale && drafts[key(shownLocale)]) || latest || { fields: {}, images: {} };
  const dirty = latest ? !same(current.fields, latest.fields) || !same(current.images, latest.images) : !!(shownLocale && drafts[key(shownLocale)]);

  function setDraft(d: Draft | null, loc = shownLocale): void {
    if (loc) {
      setDrafts(({ [key(loc)]: _, ...rest }) => (d ? { ...rest, [key(loc)]: d } : rest));
    }
  }

  async function chooseProject(): Promise<void> {
    const { canceled, paths } = await dialog.openFolder({ title: 'Choose an Expo / React Native app' });
    if (!canceled && paths[0]) {
      setChosen(paths[0]);
      setLocale(null);
    }
  }

  async function act(action: () => Promise<unknown>): Promise<void> {
    setError(null);
    try {
      await action();
    } catch (e) {
      setError(errorMessage(e));
    }
  }

  const pull = () => act(async () => project && (await queueListing(token, 'pull', { platform, project })));
  const capture = () => act(async () => project && (await queueScreenshots(token, project, platform)));
  const remove = (p: string) =>
    act(async () => {
      await hideProject(token, p);
      if (chosen === p) {
        setChosen(null);
      }
      setLocale(null);
      setProjectReloads((n) => n + 1);
    });
  const push = () =>
    act(async () => project && (await queueListing(token, 'push', { ids: pending.map((l) => l.id), platform, project })));
  const save = () =>
    act(async () => {
      if (project && shownLocale) {
        await saveListing(token, { fields: current.fields, images: current.images, locale: shownLocale, platform, project });
        setDraft(null);
        setReloads((n) => n + 1);
      }
    });

  function addLocale(): void {
    const code = newLocale.trim();
    if (code) {
      // A new locale starts as a copy of the one on screen, which is usually the one to translate.
      setDraft({ fields: { ...current.fields }, images: { ...current.images } }, code);
      setLocale(code);
      setNewLocale('');
    }
  }

  async function replaceImage(kind: string): Promise<void> {
    const { canceled, paths } = await dialog.openFile({
      filters: [{ extensions: ['png', 'jpg', 'jpeg'], name: 'Images' }],
      title: 'Choose an image',
    });
    if (!canceled && paths[0]) {
      const path = paths[0];
      await act(async () => {
        const hash = await importImage(token, path);
        setDraft({ ...current, images: { ...current.images, [kind]: hash } });
      });
    }
  }

  async function addScreenshots(set: string): Promise<void> {
    const { canceled, paths } = await dialog.openFile({
      filters: [{ extensions: ['png', 'jpg', 'jpeg'], name: 'Images' }],
      multiple: true,
      title: 'Choose screenshots',
    });
    if (canceled || !paths.length) {
      return;
    }
    await act(async () => {
      const added = await Promise.all(paths.map((path) => importImage(token, path)));
      const hashes = [...screenshots(current.images, set), ...added];
      setDraft({ ...current, images: withScreenshots(current.images, set, hashes, MAX_SCREENSHOTS[platform]) });
    });
  }

  function setField(key: string, value: string): void {
    setDraft({ ...current, fields: { ...current.fields, [key]: value } });
  }

  if (!project) {
    return (
      <View className="flex-1 items-center justify-center gap-3">
        <Text className="text-stone-500 dark:text-stone-400">Choose an app to edit its store listing.</Text>
        <Button label="Choose app…" onPress={chooseProject} />
      </View>
    );
  }

  return (
    <View className="flex-1">
      <View className="gap-2 border-b border-stone-200 px-4 py-2.5 dark:border-stone-800">
        <View className="flex-row items-center gap-2">
          <ScrollView contentContainerClassName="items-center gap-2" horizontal showsHorizontalScrollIndicator={false}>
            {projects.map((p) => (
              <View
                className={`flex-row items-center gap-1.5 rounded-md border px-2 py-1 ${
                  p === project ? 'border-blue-600 bg-blue-50 dark:bg-blue-950' : 'border-stone-300 dark:border-stone-700'
                }`}
                key={p}
              >
                <Pressable
                  accessibilityLabel={appName(p)}
                  accessibilityRole="button"
                  accessibilityState={{ selected: p === project }}
                  className="flex-row items-center gap-1.5"
                  onAccessibilityTap={() => setChosen(p)}
                  onPress={() => {
                    setChosen(p);
                    setLocale(null);
                  }}
                >
                  <ProjectIcon key={p} project={p} size={20} token={token} />
                  <Text className="text-[13px] text-stone-900 dark:text-stone-100">{appName(p)}</Text>
                </Pressable>
                {p === project && (
                  <Pressable
                    accessibilityLabel={`Remove ${appName(p)} from the list`}
                    accessibilityRole="button"
                    hitSlop={6}
                    onAccessibilityTap={() => remove(p)}
                    onPress={() => remove(p)}
                  >
                    <Text className="text-[12px] text-stone-500 dark:text-stone-400">✕</Text>
                  </Pressable>
                )}
              </View>
            ))}
          </ScrollView>
          <Button label="Choose…" onPress={chooseProject} />
        </View>
        <View className="flex-row items-center gap-2">
          <View className="flex-row gap-1">
            <Button label="iOS" onPress={() => setPlatform('ios')} primary={platform === 'ios'} />
            <Button label="Android" onPress={() => setPlatform('android')} primary={platform === 'android'} />
          </View>
          <View className="ml-auto flex-row gap-2">
            <Button label="Capture screenshots" onPress={capture} />
            <Button label="Pull from store" onPress={pull} />
            <Button
              disabled={!pending.length}
              label={pending.length ? `Push ${pending.length} edited ${pending.length === 1 ? 'locale' : 'locales'}` : 'Push'}
              onPress={push}
              primary
            />
          </View>
        </View>
      </View>
      {lastJob && (
        <Text
          className={`px-4 pt-2 ${lastJob.status === 'failed' ? 'text-orange-700 dark:text-orange-400' : 'text-stone-500 dark:text-stone-400'}`}
        >
          Job #{lastJob.id}, {describeJob(lastJob)}: {lastJob.status}
          {lastJob.status === 'failed' ? ' (its log is under Jobs)' : ''}
        </Text>
      )}
      {error && (
        <Banner
          action={
            folderGone(error, project) ? { label: 'Remove from list', onPress: () => remove(project) } : undefined
          }
          message={friendly(error, project)}
          onDismiss={() => setError(null)}
        />
      )}

      <View className="flex-1 flex-row">
        <View className="w-[180px] border-r border-stone-200 bg-white dark:border-stone-800 dark:bg-stone-900">
          <ScrollView>
            {[...new Set([...locales, ...(shownLocale ? [shownLocale] : [])])].sort().map((loc) => (
              <Pressable
                accessibilityLabel={`${loc}${pending.some((l) => l.locale === loc) ? ', edited' : ''}`}
                accessibilityRole="button"
                className={`flex-row items-center px-3 py-2 ${loc === shownLocale ? 'bg-blue-50 dark:bg-blue-950' : ''}`}
                key={loc}
                onAccessibilityTap={() => setLocale(loc)}
                onPress={() => setLocale(loc)}
              >
                <Text className="flex-1 font-mono text-[13px] text-stone-900 dark:text-stone-100">{loc}</Text>
                {pending.some((l) => l.locale === loc) && <Text className="text-blue-600 dark:text-blue-400">●</Text>}
              </Pressable>
            ))}
            <View className="flex-row gap-1 p-2">
              <TextInput
                accessibilityLabel="New locale"
                className={`flex-1 font-mono ${INPUT}`}
                onChangeText={setNewLocale}
                onSubmitEditing={addLocale}
                placeholder="fr-FR"
                placeholderTextColorClassName={PLACEHOLDER}
                value={newLocale}
              />
              <Button disabled={!newLocale.trim()} label="Add" onPress={addLocale} />
            </View>
          </ScrollView>
        </View>

        {shownLocale ? (
          <ScrollView className="flex-1" contentContainerClassName="gap-3 p-4">
            <View className="flex-row items-center gap-2">
              <Text className="text-base font-semibold text-stone-900 dark:text-stone-100">{shownLocale}</Text>
              <Text className="text-stone-500 dark:text-stone-400">
                {latest ? `${SOURCE_LABEL[latest.source]} ${when(latest.created_at)}` : 'Not on the store yet'}
              </Text>
              <View className="ml-auto flex-row gap-2">
                <Button disabled={!dirty || !latest} label="Revert" onPress={() => setDraft(null)} />
                <Button disabled={!dirty} label="Save edit" onPress={save} primary />
              </View>
            </View>
            {IMAGES[platform].map((img) => {
              const hash = current.images[img.key];
              const changed = live ? live.images[img.key] !== hash : !!hash;
              return (
                <View className="flex-row items-center gap-3" key={img.key}>
                  {hash ? (
                    <Image
                      accessibilityLabel={img.label}
                      source={{ uri: blobUrl(token, hash) }}
                      style={img.wide ? { borderRadius: 6, height: 64, width: 131 } : { borderRadius: 14, height: 64, width: 64 }}
                    />
                  ) : (
                    <View className="h-16 w-16 rounded-xl bg-stone-200 dark:bg-stone-800" />
                  )}
                  <Text className="text-stone-700 dark:text-stone-300">{img.label}</Text>
                  {changed && live && <Text className="text-blue-600 dark:text-blue-400">changed</Text>}
                  {img.editable && <Button label="Replace…" onPress={() => replaceImage(img.key)} />}
                </View>
              );
            })}
            {SCREENSHOT_SETS[platform].map((set) => (
              <ScreenshotSet
                hashes={screenshots(current.images, set.key)}
                key={set.key}
                label={set.label}
                live={live ? screenshots(live.images, set.key) : null}
                max={MAX_SCREENSHOTS[platform]}
                onAdd={() => addScreenshots(set.key)}
                onChange={(hashes) =>
                  setDraft({ ...current, images: withScreenshots(current.images, set.key, hashes, MAX_SCREENSHOTS[platform]) })
                }
                token={token}
              />
            ))}
            {FIELDS[platform].map((f) => {
              const value = current.fields[f.key] ?? '';
              const was = live?.fields[f.key] ?? '';
              const over = value.length > f.limit;
              return (
                <View className="gap-1" key={f.key}>
                  <View className="flex-row items-center gap-2">
                    <Text className="text-[13px] font-medium text-stone-900 dark:text-stone-100">{f.label}</Text>
                    {live && value !== was && <Text className="text-[12px] text-blue-600 dark:text-blue-400">changed</Text>}
                    <Text
                      className={`ml-auto text-[12px] ${over ? 'text-orange-700 dark:text-orange-400' : 'text-stone-500 dark:text-stone-400'}`}
                    >
                      {value.length} / {f.limit}
                    </Text>
                  </View>
                  <TextInput
                    accessibilityLabel={f.label}
                    className={`${INPUT} ${f.multiline ? 'min-h-[84px]' : ''}`}
                    multiline={f.multiline}
                    onChangeText={(v) => setField(f.key, v)}
                    value={value}
                  />
                  {live && value !== was && (
                    <Text className="text-[12px] text-stone-500 dark:text-stone-400" numberOfLines={3}>
                      On the store: {was || '(empty)'}
                    </Text>
                  )}
                </View>
              );
            })}
          </ScrollView>
        ) : (
          <View className="flex-1 items-center justify-center">
            <Text className="text-stone-500 dark:text-stone-400">
              Nothing pulled yet. Pull from the store to start, or add a locale.
            </Text>
          </View>
        )}

        <View className="w-[240px] border-l border-stone-200 bg-white dark:border-stone-800 dark:bg-stone-900">
          <Text className="px-3 pt-3 pb-1 text-[11px] font-bold tracking-wide text-stone-500 dark:text-stone-400">HISTORY</Text>
          <ScrollView>
            {history.map((l) => (
              <Pressable
                accessibilityHint="Loads this version into the editor"
                accessibilityLabel={`${SOURCE_LABEL[l.source]} ${when(l.created_at)}`}
                accessibilityRole="button"
                className="gap-0.5 border-b border-stone-100 px-3 py-2 dark:border-stone-800"
                key={l.id}
                onAccessibilityTap={() => setDraft({ fields: l.fields, images: l.images })}
                onPress={() => setDraft({ fields: l.fields, images: l.images })}
              >
                <Text className="text-[13px] text-stone-900 dark:text-stone-100">{SOURCE_LABEL[l.source]}</Text>
                <Text className="text-[11px] text-stone-500 dark:text-stone-400">
                  {when(l.created_at)}
                  {l.job_id ? ` · job #${l.job_id}` : ''}
                </Text>
              </Pressable>
            ))}
          </ScrollView>
        </View>
      </View>
    </View>
  );
}
