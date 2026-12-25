import {
  ActionIcon,
  Alert,
  Badge,
  Button,
  Card,
  createTheme,
  Drawer,
  Input,
  type MantineColorsTuple,
  Modal,
  NativeSelect,
  PasswordInput,
  Switch,
  TagsInput,
  TextInput,
} from "@mantine/core";

/** One strong blue. Everything else is gray, unless it needs attention. */
const brand: MantineColorsTuple = [
  "#e6f1ff",
  "#cce2ff",
  "#99c5ff",
  "#66a9ff",
  "#4797ff",
  "#1f80ff",
  "#006dfa",
  "#0062e0",
  "#0053bd",
  "#003f91",
];

const dark: MantineColorsTuple = [
  "#dee0e3",
  "#b6b9c1",
  "#8f949e",
  "#676c76",
  "#42464d",
  "#2c2f34",
  "#222428",
  "#1b1d20",
  "#131416",
  "#0b0c0d",
];

const gray: MantineColorsTuple = [
  "#f9fafa",
  "#f4f5f6",
  "#e4e7ea",
  "#d3d7db",
  "#b8bec5",
  "#8f969f",
  "#676d76",
  "#50565e",
  "#33373c",
  "#212327",
];

export const theme = createTheme({
  primaryColor: "brand",
  primaryShade: 6,
  colors: { brand, dark, gray },
  black: "#212327",
  fontFamily: "Inter Variable, system-ui, sans-serif",
  fontSizes: { xs: "12px", sm: "13px", md: "14px", lg: "16px", xl: "20px" },
  radius: { xs: "2px", sm: "4px", md: "6px", lg: "8px", xl: "12px" },
  defaultRadius: "md",
  cursorType: "pointer",
  autoContrast: true,
  respectReducedMotion: true,
  headings: { fontWeight: "600" },
  components: {
    ActionIcon: ActionIcon.extend({ defaultProps: { radius: "md" } }),
    Alert: Alert.extend({
      // Mantine's "alert" interrupts screen readers, which few of them deserve.
      defaultProps: { radius: "lg", role: "note" },
    }),
    Badge: Badge.extend({
      defaultProps: { variant: "light", radius: "sm", tt: "none", fw: 500 },
    }),
    Button: Button.extend({
      vars: (_, { size }) => ({
        root: size ? {} : { "--button-height": "var(--control)" },
      }),
      defaultProps: { fw: 500 },
    }),
    Card: Card.extend({
      defaultProps: { withBorder: true, radius: "lg", padding: "md" },
    }),
    DrawerRoot: Drawer.Root.extend({ defaultProps: { padding: "lg" } }),
    // As high as the buttons next to them.
    Input: Input.extend({
      vars: (_, { size }) => ({
        wrapper: size === "sm" ? { "--input-height": "var(--control)" } : {},
      }),
    }),
    ModalRoot: Modal.Root.extend({
      defaultProps: { radius: "lg", padding: "lg" },
    }),
    NativeSelect: NativeSelect.extend({ defaultProps: { size: "sm" } }),
    PasswordInput: PasswordInput.extend({ defaultProps: { size: "sm" } }),
    Switch: Switch.extend({ defaultProps: { size: "sm" } }),
    TagsInput: TagsInput.extend({ defaultProps: { size: "sm" } }),
    TextInput: TextInput.extend({ defaultProps: { size: "sm" } }),
  },
});
