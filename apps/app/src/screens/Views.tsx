/* The workspaces' views: each a skill that ships a page laying out what its methods return. Opened, its page is
   framed and reads its skill live; runx draws none of it. */
import { useCore } from "../store/app.js";
import type { Skill } from "../runx/views.js";
import { Icon } from "../ui/icons.js";
import { Unread } from "../ui/kit.js";
import { SkillTile } from "../ui/tiles.js";
import { skillPath, ViewFrame } from "../ui/ViewFrame.js";

/** Where a view opens. */
export const viewHref = (workspace: string, skill: Skill) => `#views/${encodeURIComponent(workspace)}/${skillPath(skill)}`;

export function Views({ workspace, path }: { readonly workspace?: string; readonly path?: string }) {
  const { skills, wsName, unread } = useCore();
  if (!skills) return <Unread title="Views" error={unread.skills} cls="views" />;
  const views = skills.skills.filter((skill) => skill.view && skill.workspace);
  const open = path ? views.find((skill) => skill.workspace === workspace && skillPath(skill) === path) : undefined;
  if (path) {
    return <section class="page views open">
      <header class="ph"><a class="install-crumb" href="#views"><Icon name="arrow" />Views</a>{open ? <h1>{open.name}</h1> : null}</header>
      <div class="view-body">{open && workspace ? <ViewFrame workspace={workspace} skill={open} /> : <p class="unread">{`No view is at ${path} here.`}</p>}</div>
    </section>;
  }
  return <section class="page views">
    <header class="ph"><h1>Views</h1>{views.length ? <span class="count">{views.length}</span> : null}</header>
    <div class="view-body">
      {views.length === 0 ? <p class="views-none">No skill here ships a page yet. A skill's view.html lays out what its methods return, and opens here.</p>
        : <div class="view-list">{views.map((skill) => <a class="view-card" href={viewHref(skill.workspace!, skill)}>
          <SkillTile name={skill.name} />
          <span><b>{skill.name}</b>{skill.description ? <em>{skill.description}</em> : null}<i>{wsName(skill.workspace!)}</i></span>
        </a>)}</div>}
    </div>
  </section>;
}
