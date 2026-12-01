/* The workspaces' views: each a skill that ships a page laying out what its methods return. Opened, its page is
   framed and reads its skill live; runx draws none of it. */
import { useMemo } from "preact/hooks";
import { useCore, useView } from "../store/app.js";
import { uri, type Skill, type SkillPage } from "../runx/views.js";
import { Icon } from "../ui/icons.js";
import { Unread } from "../ui/kit.js";
import { SkillTile } from "../ui/tiles.js";
import { skillPath, ViewFrame } from "../ui/ViewFrame.js";

/** Where a view opens. */
export const viewHref = (workspace: string, skill: Skill) => `#views/${encodeURIComponent(workspace)}/${skillPath(skill)}`;

export function Views({ workspace, path }: { readonly workspace?: string; readonly path?: string }) {
  const { skills, unread } = useCore();
  if (!skills) return <Unread title="Views" error={unread.skills} cls="views" />;
  const views = skills.skills.filter((skill) => skill.view && skill.workspace);
  const open = path ? views.find((skill) => skill.workspace === workspace && skillPath(skill) === path) : undefined;
  if (path) {
    return <section class="page views open">
      <header class="ph"><a class="install-crumb" href="#views"><Icon name="arrow" />Views</a>{open && workspace ? <span class="crumb-here"><ViewTitle workspace={workspace} skill={open} /></span> : null}</header>
      <div class="view-body">{open && workspace ? <ViewFrame workspace={workspace} skill={open} /> : <p class="unread">{`No view is at ${path} here.`}</p>}</div>
    </section>;
  }
  return <section class="page views">
    <header class="ph"><h1>Views{views.length ? <span class="count">{views.length}</span> : null}</h1></header>
    <div class="view-body">
      {views.length === 0 ? <p class="views-none">No skill here ships a page yet. A skill's view.html lays out what its methods return, and opens here.</p>
        : <div class="view-list">{views.map((skill) => <ViewCard key={`${skill.workspace}/${skill.calls}`} skill={skill} />)}</div>}
    </div>
  </section>;
}

/** What a view's own page says of itself, its title and its description, as the person reads them on the page: its
    skill's name and description until the page is read, or where it gives none. */
function useViewHead(workspace: string, skill: Skill) {
  const page = useView<SkillPage>(uri.view(workspace, skillPath(skill))).data?.page;
  return useMemo(() => {
    const head = page ? new DOMParser().parseFromString(page, "text/html") : undefined;
    return {
      title: head?.title.trim() || skill.name,
      description: head?.querySelector('meta[name="description"]')?.getAttribute("content")?.trim() || skill.description,
    };
  }, [page, skill.name, skill.description]);
}

function ViewTitle({ workspace, skill }: { readonly workspace: string; readonly skill: Skill }) {
  return <>{useViewHead(workspace, skill).title}</>;
}

/** A view in the list: its page's title and description, and the workspace it's in. */
function ViewCard({ skill }: { readonly skill: Skill }) {
  const { wsName } = useCore(), head = useViewHead(skill.workspace!, skill);
  return <a class="view-card" href={viewHref(skill.workspace!, skill)}>
    <SkillTile name={skill.name} />
    <span><b>{head.title}</b>{head.description ? <em>{head.description}</em> : null}<i>{wsName(skill.workspace!)}</i></span>
  </a>;
}
