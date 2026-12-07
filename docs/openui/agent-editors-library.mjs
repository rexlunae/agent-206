// Parser-only catalog for the Modes page's profile/team editors.
// Native mapping: AgentProfilesCard/AgentTeamsCard in crates/ui/src/{profiles,teams}.rs,
// backed by fc-dioxus Card, Field, Input, Select, Checkbox, Textarea and Button.
// Forms call user-only gateway save commands; browser/client code never writes files.
import { action, createLibrary, defineAction, defineComponent } from '@openuidev/lang-core';
import { z } from 'zod/v4';

const SaveProfile = defineAction({
  name: 'SaveProfile',
  description: 'Validate and save a profile through the gateway user command.',
  params: z.object({
    id: z.string(),
    name: z.string(),
    description: z.string(),
    mode: z.string(),
    model: z.string(),
    connection: z.string(),
    restrictCapabilities: z.boolean(),
    capabilities: z.array(z.string()),
    instructions: z.string(),
    expectedDigest: z.union([z.string(), z.null()]),
  }),
});
const SaveTeam = defineAction({
  name: 'SaveTeam',
  description: 'Validate and save a team through the gateway user command.',
  params: z.object({
    id: z.string(),
    name: z.string(),
    description: z.string(),
    coordinator: z.string(),
    members: z.array(z.string()),
    instructions: z.string(),
    expectedDigest: z.union([z.string(), z.null()]),
  }),
});
const CreateProfile = defineAction({
  name: 'CreateProfile',
  description: 'Open a blank profile editor.',
  params: z.object({}),
});
const CreateTeam = defineAction({
  name: 'CreateTeam',
  description: 'Open a blank team editor.',
  params: z.object({}),
});
const Refresh = defineAction({
  name: 'Refresh',
  description: 'Reload gateway-owned profile or team listings.',
  params: z.object({}),
});
const Cancel = defineAction({
  name: 'Cancel',
  description: 'Close an editor without saving its draft.',
  params: z.object({}),
});
const EditById = defineAction({
  name: 'EditById',
  description: 'Open the selected profile or team using the digest last reviewed.',
  params: z.object({ id: z.string(), expectedDigest: z.string() }),
});

const ProfileList = defineComponent({
  name: 'ProfileList',
  description: 'Profiles returned by the gateway, each with a reviewable edit action.',
  props: z.object({
    items: z.array(z.object({
      id: z.string(),
      name: z.string(),
      description: z.string(),
      mode: z.string(),
      model: z.string(),
      capabilities: z.array(z.string()),
      instructions: z.string(),
      digest: z.string(),
    })),
    onEdit: action(),
  }),
  component: () => null,
});
const TeamList = defineComponent({
  name: 'TeamList',
  description: 'Teams returned by the gateway, with their coordinator and member profile IDs.',
  props: z.object({
    items: z.array(z.object({
      id: z.string(),
      name: z.string(),
      description: z.string(),
      coordinator: z.string(),
      members: z.array(z.string()),
      instructions: z.string(),
      digest: z.string(),
    })),
    onEdit: action(),
  }),
  component: () => null,
});
const ProfileEditor = defineComponent({
  name: 'ProfileEditor',
  description: 'Controlled create/edit form; capability options come from mode ceilings.',
  props: z.object({
    id: z.string(),
    name: z.string(),
    description: z.string(),
    mode: z.string(),
    model: z.string(),
    connection: z.string(),
    restrictCapabilities: z.boolean(),
    capabilityOptions: z.array(z.string()),
    capabilities: z.array(z.string()),
    instructions: z.string(),
    expectedDigest: z.string(),
    saving: z.boolean(),
    onSave: action(),
    onCancel: action(),
  }),
  component: () => null,
});
const TeamEditor = defineComponent({
  name: 'TeamEditor',
  description: 'Controlled team form; usable profiles are selectable and stale member references are removable.',
  props: z.object({
    id: z.string(),
    name: z.string(),
    description: z.string(),
    coordinator: z.string(),
    availableProfiles: z.array(z.object({ id: z.string(), name: z.string() })),
    members: z.array(z.string()),
    instructions: z.string(),
    expectedDigest: z.string(),
    saving: z.boolean(),
    onSave: action(),
    onCancel: action(),
  }),
  component: () => null,
});
const Notice = defineComponent({
  name: 'Notice',
  description: 'Visible validation, conflict, permission or gateway failure with recovery guidance.',
  props: z.object({ title: z.string(), message: z.string() }),
  component: () => null,
});
const ProfilesPanel = defineComponent({
  name: 'ProfilesPanel',
  description: 'Profile list and editor on the Agent Modes settings page.',
  props: z.object({
    title: z.string(),
    description: z.string(),
    children: z.array(z.union([ProfileList.ref, ProfileEditor.ref, Notice.ref])),
    onCreate: action(),
    onRefresh: action(),
  }),
  component: () => null,
});
const TeamsPanel = defineComponent({
  name: 'TeamsPanel',
  description: 'Team list and editor on the Agent Modes settings page.',
  props: z.object({
    title: z.string(),
    description: z.string(),
    children: z.array(z.union([TeamList.ref, TeamEditor.ref, Notice.ref])),
    onCreate: action(),
    onRefresh: action(),
  }),
  component: () => null,
});
const AgentModesEditor = defineComponent({
  name: 'AgentModesEditor',
  description: 'Agent profile and team management embedded in Agent Modes.',
  props: z.object({
    title: z.string(),
    description: z.string(),
    children: z.array(z.union([ProfilesPanel.ref, TeamsPanel.ref, Notice.ref])),
  }),
  component: () => null,
});

export const library = createLibrary({
  root: 'AgentModesEditor',
  components: [
    AgentModesEditor,
    ProfilesPanel,
    TeamsPanel,
    ProfileList,
    TeamList,
    ProfileEditor,
    TeamEditor,
    Notice,
  ],
  actions: [SaveProfile, SaveTeam, CreateProfile, CreateTeam, Refresh, Cancel, EditById],
});
