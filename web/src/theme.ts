import {
  Badge,
  Button,
  Card,
  createTheme,
  type MantineColorsTuple,
  Modal,
  NativeSelect,
  PasswordInput,
  Switch,
  TagsInput,
  TextInput,
} from "@mantine/core";

/** Around the color of the icon. */
const brand: MantineColorsTuple = [
  "#e9f3ff",
  "#d3e4fc",
  "#a5c6f5",
  "#74a7ee",
  "#4c8ce8",
  "#337be5",
  "#1a6fdc",
  "#125fc4",
  "#0654b0",
  "#00489c",
];

/** Bluish and calm, from text to background. */
const dark: MantineColorsTuple = [
  "#d3d8e2",
  "#b3bac7",
  "#8d95a5",
  "#626b7c",
  "#3a4250",
  "#2b323e",
  "#1e232d",
  "#181c24",
  "#12151b",
  "#0c0e13",
];

export const theme = createTheme({
  primaryColor: "brand",
  primaryShade: { light: 6, dark: 5 },
  colors: { brand, dark },
  defaultRadius: "md",
  cursorType: "pointer",
  autoContrast: true,
  headings: { fontWeight: "650" },
  components: {
    Badge: Badge.extend({
      defaultProps: { variant: "light", radius: "sm", tt: "none", fw: 550 },
    }),
    Button: Button.extend({ defaultProps: { radius: "md" } }),
    Card: Card.extend({
      defaultProps: { withBorder: true, radius: "lg", padding: "lg" },
    }),
    Modal: Modal.extend({ defaultProps: { radius: "lg", padding: "lg" } }),
    NativeSelect: NativeSelect.extend({ defaultProps: { size: "sm" } }),
    PasswordInput: PasswordInput.extend({ defaultProps: { size: "sm" } }),
    Switch: Switch.extend({ defaultProps: { size: "md" } }),
    TagsInput: TagsInput.extend({ defaultProps: { size: "sm" } }),
    TextInput: TextInput.extend({ defaultProps: { size: "sm" } }),
  },
});
