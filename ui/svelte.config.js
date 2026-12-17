export default {
  compilerOptions: {
    // Forms copy their props into local state on purpose: each form is
    // re-created with {#key} when a different item is opened.
    warningFilter: (w) => w.code !== 'state_referenced_locally',
  },
};
