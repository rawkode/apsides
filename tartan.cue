package tartan

// How Tartan hosts this repository.

image: "assets/icon.svg"

// Issues, each with a `type`: the same four as the rest of the forge.
extensions: "issues.tartan.rawkode.academy": {
	version: "0.12.0"
	settings: properties: type: {
		name:    "type"
		kind:    "select"
		label:   "Type"
		options: ["idea", "feature", "bug", "task"]
		labels: {
			idea:    "Idea"
			feature: "Feature"
			bug:     "Bug"
			task:    "Task"
		}
	}
}

// Pull requests land branches on main, and nothing else moves it: a push is refused. People who
// administer the forge may still push. Fast-forward is for catching up with commits merged on GitHub.
extensions: "pulls.tartan.rawkode.academy": {
	version: "0.5.2"
	settings: {
		protected:  ["main"]
		strategies: ["rebase", "squash", "fast_forward"]
	}
}
