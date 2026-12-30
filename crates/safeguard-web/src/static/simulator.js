// The Simulate tab: draws a machine and runs it one event at a time.
//
// The browser holds only the scenario, a list of commands in the same syntax
// as `safeguard simulate --events`. Every change sends the whole list to
// /api/simulate, which replays it from the start. So undo is "drop the last
// command", and the server needs no sessions.

"use strict";

const simulator = (() => {
  const $id = (id) => document.getElementById(id);
  const SVG = "http://www.w3.org/2000/svg";
  let source = "";
  let machines = [];
  let sensors = [];
  let machine = null;
  let script = [];
  let positions = new Map();
  let request = 0;

  function el(tag, attrs = {}, ...children) {
    const node = document.createElement(tag);
    for (const [key, value] of Object.entries(attrs)) {
      if (key.startsWith("on")) node.addEventListener(key.slice(2), value);
      else node.setAttribute(key, value);
    }
    node.append(...children);
    return node;
  }

  function svg(tag, attrs = {}, text) {
    const node = document.createElementNS(SVG, tag);
    for (const [key, value] of Object.entries(attrs)) node.setAttribute(key, value);
    if (text !== undefined) node.textContent = text;
    return node;
  }

  function load(newSource, newMachines, newSensors) {
    source = newSource;
    machines = newMachines.filter((m) => m.initial);
    sensors = newSensors;
    $id("sim-empty").hidden = machines.length > 0;
    $id("sim-body").hidden = machines.length === 0;
    if (machines.length === 0) {
      $id("sim-empty").textContent =
        "Nothing to run yet. The program needs to parse and have an initial state.";
      return;
    }
    const picker = $id("sim-machine");
    picker.replaceChildren(...machines.map((m) => el("option", { value: m.name }, m.name)));
    picker.hidden = machines.length < 2;
    start(machines[0]);
  }

  function start(newMachine) {
    machine = newMachine;
    script = [];
    $id("sim-events").replaceChildren(...machine.events.map(eventForm));
    $id("sim-sensors").replaceChildren(...sensors.map(sensorInput));
    $id("sim-sensors-section").hidden = sensors.length === 0;
    draw();
    run();
  }

  // ─── Controls ──────────────────────────────────────────────────────

  function valueInput(ty, label) {
    return ty === "bool"
      ? el("input", { type: "checkbox", "aria-label": label })
      : el("input", { type: ty === "string" ? "text" : "number", step: "any", value: "0", "aria-label": label });
  }

  const read = (input) => (input.type === "checkbox" ? String(input.checked) : input.value || "0");

  function eventForm(event) {
    const inputs = event.params.map((p) => valueInput(p.ty, `${event.name} ${p.name}`));
    const form = el(
      "form",
      {
        class: "sim-event",
        "data-event": event.name,
        onsubmit: (e) => {
          e.preventDefault();
          const args = event.params.map((p, i) => `${p.name}=${read(inputs[i])}`);
          send(event.name + (args.length ? `(${args.join(", ")})` : ""));
        },
      },
      el("button", { type: "submit" }, event.name),
    );
    event.params.forEach((p, i) => form.append(el("label", {}, `${p.name} `, inputs[i])));
    return form;
  }

  function sensorInput(sensor) {
    const input = valueInput(sensor.ty, sensor.name);
    input.dataset.sensor = sensor.name;
    input.addEventListener("change", () => send(`${sensor.name}=${read(input)}`));
    return el("label", { class: "sim-sensor" }, input, ` ${sensor.name}`);
  }

  /** Put every sensor control back in step with the scenario, after an undo. */
  function syncSensors() {
    for (const input of $id("sim-sensors").querySelectorAll("input")) {
      const prefix = `${input.dataset.sensor}=`;
      const last = script.filter((c) => c.startsWith(prefix)).pop();
      const value = last ? last.slice(prefix.length) : null;
      if (input.type === "checkbox") input.checked = value === "true";
      else input.value = value ?? (input.type === "number" ? "0" : "");
    }
  }

  function send(command) {
    script.push(command);
    run(command);
  }

  // ─── Running ───────────────────────────────────────────────────────

  async function run(newest) {
    const mine = ++request;
    let result;
    try {
      const resp = await fetch("/api/simulate", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ source, machine: machine.name, script: script.join("\n") }),
      });
      result = await resp.json();
      if (!resp.ok) throw new Error(result.error);
    } catch (e) {
      if (mine !== request) return;
      // Keep the scenario valid: drop the command the server refused.
      if (newest !== undefined) script.pop();
      syncSensors();
      note(e.message, true);
      return;
    }
    if (mine !== request) return; // a newer request has been sent
    const isEvent = newest !== undefined && !/^\w+=/.test(newest);
    show(result, isEvent);
  }

  const OUTCOMES = {
    moved: (s) => `${s.from} → ${s.to}`,
    ignored: (s) => `ignored in ${s.from}`,
    guards_failed: (s) => `fault: no guard passed in ${s.from}`,
    no_handler: (s) => `fault: no handler in ${s.from}`,
  };

  function show(result, animate) {
    const last = result.steps[result.steps.length - 1];
    $id("sim-state").textContent = result.state;
    note(
      result.broken_requirements.length
        ? `Outside what this state requires: ${result.broken_requirements.join("; ")}`
        : "",
    );

    const items = result.steps.map((s) => {
      const fault = s.outcome === "guards_failed" || s.outcome === "no_handler";
      const item = el("li", { class: fault ? "fault" : "" }, el("b", {}, s.event), ` ${OUTCOMES[s.outcome](s)}`);
      for (const call of s.calls) item.append(el("code", {}, call));
      return item;
    });
    if (result.initial_calls.length) {
      const item = el("li", {}, el("b", {}, "start"));
      for (const call of result.initial_calls) item.append(el("code", {}, call));
      items.unshift(item);
    }
    $id("sim-log").replaceChildren(...items.reverse());
    $id("sim-undo").disabled = script.length === 0;

    const diagram = $id("sim-diagram");
    for (const node of diagram.querySelectorAll("[data-state]")) {
      node.classList.toggle("current", node.dataset.state === result.state);
      node.classList.toggle(
        "faulted",
        node.dataset.state === result.state && !!last && last.outcome !== "moved" && last.outcome !== "ignored",
      );
    }
    for (const edge of diagram.querySelectorAll("[data-from]")) {
      edge.classList.toggle(
        "fired",
        !!last && last.outcome === "moved" && edge.dataset.from === last.from && edge.dataset.to === last.to,
      );
    }
    // Buttons that have a handler here come first to the eye.
    for (const form of $id("sim-events").children) {
      const handled = machine.transitions.some((t) => t.from === result.state && t.event === form.dataset.event);
      form.classList.toggle("unhandled", !handled);
    }
    if (animate && last && last.outcome === "moved" && last.from !== last.to) {
      travel(positions.get(last.from), positions.get(last.to));
    }
  }

  function note(text, isError = false) {
    $id("sim-note").textContent = text;
    $id("sim-note").className = isError ? "error" : "";
  }

  // ─── Diagram ───────────────────────────────────────────────────────

  const WIDTH = 640;
  const HEIGHT = 340;
  const boxWidth = (name) => Math.max(74, name.length * 7.6 + 24);

  function draw() {
    const diagram = $id("sim-diagram");
    diagram.setAttribute("viewBox", `0 0 ${WIDTH} ${HEIGHT}`);
    positions = new Map(
      machine.states.map((name, i) => {
        // States sit on an ellipse, in source order, starting at the left.
        const angle = Math.PI + (2 * Math.PI * i) / machine.states.length;
        const alone = machine.states.length === 1;
        return [
          name,
          {
            x: WIDTH / 2 + (alone ? 0 : Math.cos(angle) * (WIDTH / 2 - 90)),
            y: HEIGHT / 2 + (alone ? 0 : Math.sin(angle) * (HEIGHT / 2 - 42)),
          },
        ];
      }),
    );

    const marker = svg("marker", {
      id: "sim-arrow", viewBox: "0 0 8 8", refX: 7, refY: 4,
      markerWidth: 7, markerHeight: 7, orient: "auto-start-reverse",
    });
    marker.append(svg("path", { d: "M0,0 L8,4 L0,8 z" }));
    const defs = svg("defs");
    defs.append(marker);

    // One arrow per pair of states, listing its events.
    const arrows = new Map();
    for (const t of machine.transitions) {
      const key = `${t.from}\n${t.to}`;
      const arrow = arrows.get(key) ?? { from: t.from, to: t.to, events: new Set(), global: true };
      arrow.events.add(t.event);
      arrow.global &&= t.global;
      arrows.set(key, arrow);
    }
    const nodes = machine.states.map((name) => {
      const { x, y } = positions.get(name);
      const w = boxWidth(name);
      const group = svg("g", { "data-state": name, class: "sim-node" });
      group.append(
        svg("rect", { x: x - w / 2, y: y - 17, width: w, height: 34, rx: 8 }),
        svg("text", { x, y: y + 4.5 }, name),
      );
      if (name === machine.initial) {
        group.append(svg("circle", { cx: x - w / 2, cy: y - 17, r: 4.5, class: "sim-initial" }));
      }
      return group;
    });
    diagram.replaceChildren(defs, ...[...arrows.values()].flatMap(drawArrow), ...nodes);
  }

  /** Where the line from a box's centre towards (tx, ty) crosses its edge. */
  function edgeOf(name, tx, ty) {
    const { x, y } = positions.get(name);
    const [dx, dy] = [tx - x, ty - y];
    const scale = 1 / Math.max(Math.abs(dx) / (boxWidth(name) / 2 + 3), Math.abs(dy) / 20, 1e-6);
    return { x: x + dx * scale, y: y + dy * scale };
  }

  function drawArrow({ from, to, events, global }) {
    const a = positions.get(from);
    const b = positions.get(to);
    let d;
    let label;
    if (from === to) {
      const side = a.y > HEIGHT / 2 ? 1 : -1;
      d = `M${a.x - 14},${a.y + side * 18} c-6,${side * 24} 34,${side * 24} 28,0`;
      label = null; // the tooltip lists the events; a label here would collide
    } else {
      // Bend to one side, so A→B and B→A do not overlap.
      const [dx, dy] = [b.x - a.x, b.y - a.y];
      const length = Math.hypot(dx, dy);
      const bend = 26;
      const cx = (a.x + b.x) / 2 - (dy / length) * bend;
      const cy = (a.y + b.y) / 2 + (dx / length) * bend;
      const start = edgeOf(from, cx, cy);
      const end = edgeOf(to, cx, cy);
      d = `M${start.x},${start.y} Q${cx},${cy} ${end.x},${end.y}`;
      label = { x: (start.x + 2 * cx + end.x) / 4, y: (start.y + 2 * cy + end.y) / 4 };
    }
    const names = [...events];
    const group = svg("g", { "data-from": from, "data-to": to, class: `sim-edge${global ? " global" : ""}` });
    group.append(svg("title", {}, `${from} → ${to}: ${names.join(", ")}`));
    group.append(svg("path", { d, "marker-end": "url(#sim-arrow)" }));
    if (label && !global) {
      const text = names.length > 1 ? `${names[0]} +${names.length - 1}` : names[0];
      group.append(svg("text", { x: label.x, y: label.y + 3 }, text));
    }
    return [group];
  }

  function travel(a, b) {
    if (window.matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    const dot = svg("circle", { r: 6, class: "sim-token" });
    $id("sim-diagram").append(dot);
    dot.animate(
      [
        { transform: `translate(${a.x}px, ${a.y}px)` },
        { transform: `translate(${b.x}px, ${b.y}px)` },
      ],
      { duration: 420, easing: "ease-in-out" },
    ).onfinish = () => dot.remove();
  }

  // ─── Toolbar ───────────────────────────────────────────────────────

  $id("sim-machine").addEventListener("change", (e) => {
    start(machines.find((m) => m.name === e.target.value));
  });
  $id("sim-undo").addEventListener("click", () => {
    script.pop();
    syncSensors();
    run();
  });
  $id("sim-reset").addEventListener("click", () => {
    script = [];
    syncSensors();
    run();
  });
  $id("sim-copy").addEventListener("click", async () => {
    const which = machines.length > 1 ? ` --machine ${machine.name}` : "";
    try {
      await navigator.clipboard.writeText(`safeguard simulate input.sg${which} --events "${script.join(" ")}"`);
      note("Copied.");
    } catch {
      note("Your browser did not allow copying.", true);
    }
  });

  return { load };
})();
