# Git module

Helpers for cloning, pulling, and committing to git repos.

Access tokens never go into a remote url: git gets them per command, as an
`Authorization` header in its environment (see `GitAuth`), so they are not
saved in the clone's `.git/config` nor visible on the git command line.
