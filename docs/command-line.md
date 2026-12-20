# Command line

The `lycoris` command starts the app, or hands its arguments to the app that is already running.

```text
lycoris [options] [path | github-url]
lycoris clone <url|owner/repo> [--branch <name>] [dir]
lycoris pr <number|url>
lycoris issue <number|url>
```

`lycoris --help` prints this usage, and `lycoris --version` the version.

- [Open a path](#open-a-path)
- [Open a GitHub link](#open-a-github-link)
- [clone](#clone)
- [pr and issue](#pr-and-issue)
- [Options](#options)
- [One instance](#one-instance)
- [Mistakes on the command line](#mistakes-on-the-command-line)

## Open a path

```sh
lycoris                  # start the app
lycoris .                # the repository that contains the current folder
lycoris ~/code/project   # a repository folder
lycoris src/main.rs      # a file: opens in the Code screen
```

`lycoris <path>` opens the repository that contains the path.
A repository that is not in the list yet is added.
A path to a file opens that file in the Code screen.
A folder that is not a git repository gets the same offer as "Add local repository…": create one there.

Relative paths are resolved against the folder the command runs in.

## Open a GitHub link

```sh
lycoris https://github.com/owner/repo/pull/42
```

| Link | Where it opens |
| --- | --- |
| a pull request, or a commit of a pull request | the pull request, in the app |
| an issue | the issue, in the app |
| a workflow run | the run, in Actions |
| a commit | History, when a clone of that repository is in the list |
| a file (`/blob/…`, with or without `#L<n>`) or a folder (`/tree/…`) | the Code screen, when a clone of that repository is in the list |
| anything else | your browser |

Pull requests, issues and runs need a signed-in account for the link's host; without one, the link opens in the browser.
A commit or file link without a matching clone opens in the browser too.

"Open GitHub URL…" in the command palette does the same for a pasted link.

## clone

```sh
lycoris clone owner/repo
lycoris clone https://github.com/owner/repo.git
lycoris clone owner/repo --branch develop ~/code/repo
```

The clone starts in the background; the status bar shows its progress.

- The target is a URL or the `owner/repo` shorthand.
- `--branch <name>` (or `-b <name>`, or `--branch=<name>`) checks out that branch.
- `dir` is where the clone goes.
  Without it, the clone goes into the clone folder, under the repository's name.

## pr and issue

```sh
lycoris pr 42
lycoris issue '#17'
lycoris pr https://github.com/owner/repo/pull/42
```

A number, with or without `#`, means that pull request or issue in the repository of the current folder.
That repository needs a GitHub remote.
A URL works from anywhere.

## Options

| Option | What it does |
| --- | --- |
| `-h`, `--help` | print the usage and exit |
| `-V`, `--version` | print the version and exit |
| `--background` | start without a window. This is what the login autostart entry runs. It only applies while "Keep running after the window closes" is on in Settings; otherwise the window opens |
| `--exit-after-first-frame` | start, print the start-up timings once the first frame is drawn, and quit |
| `--measure-idle <seconds>` | start, stay idle for that long, print the CPU and memory used, and quit |
| `--measure-frames <seconds>` | start, record while you use the window, print the draw times and input latencies, and quit. Needs a build with `--features profiler` |
| `--` | everything after it is taken literally, as a path or a URL |

The three measuring options start an instance of their own, even while Lycoris is running.

`LYCORIS_LOG` sets what is logged; see [Troubleshooting](troubleshooting.md#logs).

## One instance

Lycoris runs once per user.
Starting it again does not open a second window: the new launch hands its arguments and its folder to the running app, prints "Opened in the running Lycoris." and exits at once.
So `lycoris <path>`, `lycoris pr 42` and the other commands work the same whether Lycoris is already open or not.

What happens to the window depends on the display server:

- **X11:** the window comes to the front and takes focus.
- **Wayland:** the command still takes effect in the running window, but the window is only marked urgent, so its taskbar entry is highlighted.
  It is not raised, because Wayland compositors do not let an application take focus by itself.

If the running app does not answer, the new launch starts normally instead.

## Mistakes on the command line

Nothing is printed for a mistake; the app tells you in its window.

- An option Lycoris does not know is ignored, so flags a desktop launcher adds do no harm.
- A subcommand with a missing or wrong value, such as `lycoris pr abc`, shows a warning in the window.
- `lycoris pr <number>` outside a GitHub repository shows "No GitHub repository found in that directory".
