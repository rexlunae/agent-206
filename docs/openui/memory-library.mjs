// Parser-only catalog for the project-memory screen; this is not an app runtime.
// The native mapping is Memory() in crates/ui/src/memory.rs, using fc-dioxus
// Field, NativeSelect, Input, Textarea, Card, Button, Alert, and project Signals.
// Field values are controlled bindings; project selection pushes a deep link;
// the three task actions map to the corresponding memory extension tools.
import { action, createLibrary, defineAction, defineComponent } from '@openuidev/lang-core';
import { z } from 'zod/v4';

const SelectProject = defineAction({
  name: 'SelectProject',
  description: 'Select a project and update the project-memory deep link.',
  params: z.object({ projectId: z.string() }),
});
const SearchMemory = defineAction({
  name: 'SearchMemory',
  description: 'Search the selected project memory using the granted extension tool.',
  params: z.object({ projectId: z.string(), query: z.string() }),
});
const ReadMemory = defineAction({
  name: 'ReadMemory',
  description: 'Read a bounded Markdown path from the selected project memory.',
  params: z.object({
    projectId: z.string(),
    path: z.string(),
    from: z.number().int().positive(),
  }),
});
const AppendMemory = defineAction({
  name: 'AppendMemory',
  description: 'Append text to a Markdown note through the granted extension tool.',
  params: z.object({ projectId: z.string(), path: z.string(), text: z.string() }),
});

const ProjectPicker = defineComponent({
  name: 'ProjectPicker',
  description: 'Project selector populated from the connected gateway snapshot.',
  props: z.object({ label: z.string(), value: z.string(), onChange: action() }),
  component: () => null,
});
const TextField = defineComponent({
  name: 'TextField',
  description: 'Labeled, controlled single-line field bound to OpenUI state.',
  props: z.object({
    label: z.string(),
    value: z.string(),
    placeholder: z.string().optional(),
  }),
  component: () => null,
});
const TextArea = defineComponent({
  name: 'TextArea',
  description: 'Labeled, controlled multiline field bound to OpenUI state.',
  props: z.object({
    label: z.string(),
    value: z.string(),
    placeholder: z.string().optional(),
  }),
  component: () => null,
});
const Button = defineComponent({
  name: 'Button',
  description: 'Visible, disabled-aware action button.',
  props: z.object({
    label: z.string().min(1),
    disabled: z.boolean(),
    onPress: action(),
  }),
  component: () => null,
});
const Notice = defineComponent({
  name: 'Notice',
  description: 'Informational or permission notice.',
  props: z.object({ title: z.string(), message: z.string() }),
  component: () => null,
});
const Result = defineComponent({
  name: 'Result',
  description: 'Bounded tool response shown as readable preformatted text.',
  props: z.object({ title: z.string(), text: z.string() }),
  component: () => null,
});
const Card = defineComponent({
  name: 'Card',
  description: 'Titled memory task section with fields and actions.',
  props: z.object({
    title: z.string(),
    description: z.string(),
    children: z.array(z.union([TextField.ref, TextArea.ref, Button.ref])),
  }),
  component: () => null,
});
const MemoryPage = defineComponent({
  name: 'MemoryPage',
  description: 'Project-scoped memory workspace.',
  props: z.object({
    title: z.string(),
    description: z.string(),
    children: z.array(
      z.union([ProjectPicker.ref, Notice.ref, Card.ref, Result.ref]),
    ),
  }),
  component: () => null,
});

export const library = createLibrary({
  root: 'MemoryPage',
  components: [
    MemoryPage,
    ProjectPicker,
    Notice,
    Card,
    TextField,
    TextArea,
    Button,
    Result,
  ],
  actions: [SelectProject, SearchMemory, ReadMemory, AppendMemory],
});
