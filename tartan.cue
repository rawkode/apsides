package tartan

// How Tartan hosts this repository.

image: "assets/icon.svg"

// Issues, each with a `type`: the same four as the rest of the forge.
extensions: "issues.tartan.rawkode.academy": {
	version: "0.13.0"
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
// Enable checks: [{project: "apsides", pipeline: "test"}, {project: "apsides", pipeline: "quint"}]
// only after repository ID 01maj17a8qpvjz6zk3njea12hp is added to ci.allowed_repos in
// tartan/monorepo/gitops/forge.cue and both pipelines pass on main.
extensions: "pulls.tartan.rawkode.academy": {
	version: "0.6.0"
	settings: {
		protected:  ["main"]
		strategies: ["rebase", "squash", "fast_forward"]
	}
}

// Builds shows every run of this repository's checks, live and with its output.
extensions: "cuenv-build.tartan.rawkode.academy": {
	version:  "0.8.0"
	settings: {}
}

// Reviews follow branch tips. Delivery follows the Issues and Reviews installed here.
extensions: "reviews.tartan.rawkode.academy": {
	version:  "0.2.0"
	settings: {}
}
extensions: "delivery.tartan.rawkode.academy": {
	version:  "0.1.3"
	settings: {}
}

// Releases, tagged `v1.2.0` (no tags exist yet).
extensions: "releases.tartan.rawkode.academy": {
	version:  "0.2.0"
	settings: {}
}

// Allows branch CI runs to fetch pinned Kubernetes and CNPG schemas from raw.githubusercontent.com
// (not in the forge's global egress allowlist). No service trusts this environment.
extensions: "environments.tartan.rawkode.academy": {
	version: "0.3.0"
	settings: environments: ci: {
		branches: ["*"]
		hosts: ["raw.githubusercontent.com"]
	}
}

// Main, and the tags on it, are copied to GitHub after every push (fast-forward only).
// After landing, create the deploy key in Tartan Settings and add it on GitHub with write access.
extensions: "mirrors.tartan.rawkode.academy": {
	version: "0.2.0"
	settings: mirrors: github: {
		url:  "git@github.com:rawkode/apsides.git"
		push: "fast-forward"
	}
}
