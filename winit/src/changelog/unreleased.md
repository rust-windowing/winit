The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/).

The sections should follow the order `Added`, `Changed`, `Deprecated`,
`Removed`, and `Fixed`.

Platform specific changed should be added to the end of the section and grouped
by platform name. Common API additions should have `, implemented` at the end
for platforms where the API was initially implemented. See the following example
on how to add them:

```md
### Added

- Add `Window::turbo()`, implemented on X11, Wayland, and Web.
- On X11, add `Window::some_rare_api`.
- On X11, add `Window::even_more_rare_api`.
- On Wayland, add `Window::common_api`.
- On Windows, add `Window::some_rare_api`.
```

When the change requires non-trivial amount of work for users to comply
with it, the migration guide should be added below the entry, like:

```md
- Deprecate `Window` creation outside of `EventLoop::run`

  This was done to simply migration in the future. Consider the
  following code:

  // Code snippet.

  To migrate it we should do X, Y, and then Z, for example:

  // Code snippet.

```

The migration guide could reference other migration examples in the current
changelog entry.

### Changed

- Bump MSRV from `1.86` to `1.88`.

### Fixed

- On macOS, fix `ActiveEventLoop::start_drag` starting a drag that never runs, after which the next call panicked.
- On Wayland, fix minimum and maximum size hints being off by the client-side decoration borders, and being lost when toggling `Window::set_resizable`.
- On Wayland, fix sizes with resize increments not being the minimum surface size plus whole increments, including when an interactive resize ends, and a panic on a zero increment.

## Unreleased

### Fixed

- On Windows, fix events buffered during `WindowEvent::RedrawRequested` or
  `ApplicationHandler::about_to_wait` being stranded until an unrelated OS message wakes the
  event loop.
- On Windows, avoid blocking after `exit()` is called from `about_to_wait` or
  `can_create_surfaces`.
- On Windows, prevent stale buffered events from leaking between event loop runs.

