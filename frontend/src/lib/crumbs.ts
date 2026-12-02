import { page, type Switcher } from './page.svelte';
import { strnatcmp } from './natsort';
import type { ProjectPageData } from './api';

/** Upstream `Environment::compareNames`: production, staging, development, then natural order. */
export function compareEnvironmentNames(a: string, b: string): number {
  const order = ['production', 'staging', 'development'];
  const rank = (n: string) => {
    const i = order.indexOf(n.toLowerCase());
    return i === -1 ? order.length : i;
  };
  return rank(a) - rank(b) || strnatcmp(a.toLowerCase(), b.toLowerCase());
}

/** Project (and environment) switchers in the top bar breadcrumb. */
export function setProjectCrumbs(data: ProjectPageData, envUuid?: string): void {
  const switchers: Switcher[] = [
    {
      heading: 'Projects',
      title: 'Switch project',
      label: data.project.name,
      uuid: data.project.uuid,
      items: data.projects.map((p) => ({ label: p.name, uuid: p.uuid, href: `/project/${p.uuid}`, active: p.uuid === data.project.uuid })),
    },
  ];
  const env = envUuid ? data.environments.find((e) => e.uuid === envUuid) : undefined;
  if (env) {
    switchers.push({
      heading: 'Environments',
      title: 'Switch environment',
      label: env.name,
      items: data.environments.map((e) => ({
        label: e.name,
        href: `/project/${data.project.uuid}/environment/${e.uuid}`,
        active: e.uuid === env.uuid,
      })),
    });
  }
  page.switchers = switchers;
}

/**
 * `$resourceItems` of components/top-breadcrumb.blade.php: the applications, databases and services of the
 * environment, sorted by name, for the "Resources" switcher of a resource page.
 */
export function resourceSwitchItems(
  res: { applications?: { uuid: string; name: string }[]; databases?: { uuid: string; name: string }[]; services?: { uuid: string; name: string }[] },
  project: string,
  env: string,
  active: string,
): { label: string; uuid: string; href: string; active: boolean }[] {
  const base = `/project/${project}/environment/${env}`;
  const item = (kind: string) => (r: { uuid: string; name: string }) => ({ label: r.name, uuid: r.uuid, href: `${base}/${kind}/${r.uuid}`, active: r.uuid === active });
  return [
    ...(res.applications ?? []).map(item('application')),
    ...(res.databases ?? []).map(item('database')),
    ...(res.services ?? []).map(item('service')),
  ].sort((a, b) => strnatcmp(a.label.toLowerCase(), b.label.toLowerCase()));
}
