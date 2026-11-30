#!/usr/bin/env python3
"""First use through one real terminal session, with isolated runtime settings.

The executable called ``claude`` is a stand-in on PATH. Setup may discover it,
but no agent, hook, or project check is run by this fixture.
"""

import difflib
import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

sys.dont_write_bytecode = True
from review_refinement import Session

binary = str(Path(sys.argv[1]).resolve())

# Claude Code's CLI as setup's MCP step runs it: `mcp add` and `mcp remove`
# change .claude.json as Claude Code 2.1.296 does. Any other call would be an
# agent session, which setup never starts.
CLAUDE = '''
import json, os, sys
from pathlib import Path
args = sys.argv[1:]
config = Path(os.environ.get('CLAUDE_CONFIG_DIR') or os.environ['HOME']) / '.claude.json'
data = json.loads(config.read_text()) if config.exists() else {{}}
servers = data.setdefault('mcpServers', {{}})
if args[:6] == ['mcp', 'add', '--scope', 'user', 'dispatch', '--'] and len(args) > 6 \\
        and 'dispatch' not in servers:
    servers['dispatch'] = {{'type': 'stdio', 'command': args[6], 'args': args[7:], 'env': {{}}}}
elif args == ['mcp', 'remove', '--scope', 'user', 'dispatch'] and 'dispatch' in servers:
    del servers['dispatch']
else:
    Path({ran!r}).touch()
    sys.exit(91)
config.parent.mkdir(parents=True, exist_ok=True)
config.write_text(json.dumps(data, indent=2))
'''


class Case:
    def __init__(self, parent, name):
        self.base = parent / name
        self.source = self.base / 'project'
        self.home = self.base / 'home'
        self.state = self.base / 'state'
        self.bin = self.base / 'bin'
        for path in (self.source, self.home, self.bin):
            path.mkdir(parents=True)
        self.config = self.source / 'dispatch.yml'
        self.settings = self.home / '.claude' / 'settings.json'
        self.ran = self.base / 'project-code-ran'
        self.agent_ran = self.base / 'agent-ran'
        (self.source / 'verify.sh').write_text(f'touch "{self.ran}"\n')
        (self.source / 'Makefile').write_text(f'test:\n\ttouch "{self.ran}"\n')
        # Discovery needs an executable on PATH, not a real provider call.
        stand_in = self.bin / 'claude'
        stand_in.write_text(f'#!{sys.executable}\n' + CLAUDE.format(ran=str(self.agent_ran)))
        stand_in.chmod(0o755)
        self.env = {
            'HOME': str(self.home),
            'CLAUDE_CONFIG_DIR': str(self.home / '.claude'),
            'CODEX_HOME': str(self.home / '.codex'),
            'HERMES_HOME': str(self.home / '.hermes'),
            'PATH': str(self.bin) + os.pathsep + '/usr/bin:/bin',
            'NO_COLOR': '1',
        }
        self.captures = Path(os.environ.get('DISPATCH_FIRST_USE_CAPTURES', str(self.base / 'captures')))
        self.sessions = 0

    def session(self, name, args=('setup',), plain=True):
        self.sessions += 1
        return Session([binary, '--state-dir', str(self.state)] + ['--plain'] * plain + list(args),
                       self.source, self.captures, name, env=self.env, width=120, height=44)

    def consent_records(self):
        # Check consent; native and launch consent are native-… and launch-….
        return [path for path in (self.state / 'projects').glob('*.json') if '-' not in path.name]

    def launch_consent(self):
        records = list((self.state / 'projects').glob('launch-*.json'))
        assert len(records) <= 1, records
        return json.loads(records[0].read_text()) if records else None

    def watcher_record(self):
        records = [path for path in (self.state / 'watchers').glob('*.json')
                   if path.name.count('.') == 1]
        assert len(records) == 1, records
        record = json.loads(records[0].read_text())
        assert Path(record['root']) == self.source.resolve(), record
        assert record['background'] and record['discovery_ready'], record
        os.kill(record['identity']['pid'], 0)

    def stand_in(self, name):
        """An agent's executable on PATH, which setup must never run."""
        path = self.bin / name
        path.write_text(f'#!/bin/sh\ntouch "{self.agent_ran}"\nexit 91\n')
        path.chmod(0o755)

    def __enter__(self):
        return self

    def __exit__(self, *_):
        # A failed assertion must still stop the background owner before the
        # temporary project is removed.
        stopped = subprocess.run([binary, '--state-dir', str(self.state), 'stop'],
                                 cwd=self.source, capture_output=True,
                                 env=dict(os.environ, **self.env))
        assert stopped.returncode == 0, stopped.stderr.decode()


# The full texts setup's Show rows print, built as Dispatch builds them.
SCOPE = ("Checks run project code, including code an agent wrote, on this host with your permissions, "
         "not in a sandbox. This grant covers Work a runtime registers, Work you attach or finish yourself, "
         "and Work Dispatch finishes when its session ends or its worktree is removed. Checks may run in the "
         "Work's workspace, or on the source as it is then with the Work's change in this project's check "
         "workspace at accept and at a finish that finds the source moved. Nothing is applied by this. If the "
         "checks change, Dispatch asks again.")
CLAUDE_WAITER = ("The second Stop hook waits in the background after each turn, for at most 8 hours, to wake "
                 "the session when its Work is asked to catch up with a landing. With SubagentStart and "
                 "SubagentStop, each subagent in its own worktree is Work of its own.")
HERMES_CONSENT = ("Hermes asks you once for each of these hooks, at its next start in a terminal, and they "
                  "don't run until you allow them (hermes hooks list shows which are allowed); a run without "
                  "a terminal needs hermes --accept-hooks.")
HERMES_PRE_VERIFY = ("The pre_verify hook is new: at the end of a turn that edited files, it gives the agent "
                     "an ask to catch up if one waits, so Hermes asks you about it once more, the first time "
                     "Hermes starts. ")
MARKER = '# Added by dispatch setup, which removes it unless it is edited.'
CONNECT = ("Connect Dispatch to your agents\nEach agent below can then start Dispatch's MCP server, dispatch "
           "mcp, in the project it works in, to see that project's Work, wait on it, and get what dispatch "
           "accept would land. Dispatch's tools only read, launch what your launch consent allows, or relay "
           "messages; none of them lands Work. This is for your user, in every project; Runtime "
           "integrations… removes it.")
CODEX_APPROVE = ('default_tools_approval_mode = "approve" lets Codex call Dispatch\'s tools without asking '
                 'you each time: codex exec refuses every call to them otherwise.')
LAUNCHES = ("An orchestrating agent connected through dispatch mcp may start the agents you allow here, each "
            "on a task it gives, with at most {} of this project's native runs running at once, counting runs "
            "you start yourself. Each runs on this machine with your permissions, not in a sandbox, in its own "
            "snapshot of the project, and this project's checks run there too. Allowing this is the same "
            "acknowledgement as --allow-unsafe-local, given once for these agents. Dispatch lands nothing they "
            "make in this project until you run dispatch accept; unsandboxed, they can still change any file "
            "you can.")


def check_consent_text(commands, standing='No standing check consent has been given.'):
    listed = '\n'.join(f'  {command}' for command in commands)
    return f'Allow checks for this project?\nExact commands:\n{listed}\n{standing}\n{SCOPE}'


def claude_hooks(command):
    """Dispatch's Claude Code hooks, as serde_json prints them."""
    def entry(timeout, matcher=None, wait=False):
        hook = {'command': command + '-wait' if wait else command, 'timeout': timeout, 'type': 'command'}
        if wait:
            hook['asyncRewake'] = True
        return {'hooks': [hook], **({'matcher': matcher} if matcher else {})}
    return json.dumps({'hooks': {
        'Notification': [entry(5, 'permission_prompt|idle_prompt|agent_needs_input')],
        'PostToolUse': [entry(5)], 'PreToolUse': [entry(300, 'ExitWorktree')],
        'SessionEnd': [entry(5)], 'SessionStart': [entry(60)], 'Stop': [entry(5), entry(28800, wait=True)],
        'SubagentStart': [entry(60)], 'SubagentStop': [entry(60)], 'WorktreeRemove': [entry(300)]}},
        indent=2, sort_keys=True)


def claude_hooks_text(case, previous=None):
    """Install with no `previous` command, else Update."""
    command = f"'{binary}' --state-dir '{case.state}' hook claude"
    if previous is None:
        return (f'Claude Code hooks · Install\nAdd these hooks to {case.settings}?\n{claude_hooks(command)}\n'
                f'{CLAUDE_WAITER}\nOther settings and hooks are kept (key order may change); a backup is '
                'kept beside the file.')
    commands = (f'Hook command, unchanged: {command}' if previous == command
                else f'Existing hook command: {previous}\nNew hook command: {command}')
    return (f"Claude Code hooks · Update\nUpdate Dispatch's hooks in {case.settings}?\n{commands}\n"
            f"Dispatch's hooks there are replaced by exactly these:\n{claude_hooks(command)}\n{CLAUDE_WAITER}\n"
            'Other settings and hooks are kept; a backup is kept beside the file.')


def hermes_command(case, executable=None):
    return f"'{executable or binary}' --state-dir '{case.state}' hook hermes"


def hermes_entries(case):
    command = json.dumps(hermes_command(case))
    return ''.join(f'  {event}:\n    - command: {command}\n      timeout: {timeout}\n'
                   for event, timeout in (('on_session_finalize', 300), ('pre_llm_call', 5), ('pre_verify', 5)))


def hermes_update_text(case, config, commands, pre_verify=''):
    return (f"Hermes hook · Update\nUpdate Dispatch's hooks in {config}?\n{commands}\nDispatch's block is "
            f"replaced by exactly these:\n{hermes_entries(case)}Nothing else in the file changes; a backup is "
            f"kept beside the file. {pre_verify}{HERMES_CONSENT}")


def launches_text(at_most, executables, verify):
    """`executables`: one `<Agent>: <path>` line each."""
    checks = '\n'.join(f'  {check}' for check in verify) or '  (none)'
    return (f'Agents an orchestrator may launch\n{LAUNCHES.format(at_most)}\n{executables}\nBaseline checks:\n'
            f'  (none)\nVerification checks:\n{checks}')


def assert_only_config_added(case):
    """Setup wrote the project's configuration and no other file there."""
    names = sorted(path.name for path in case.source.iterdir())
    assert names == ['Makefile', 'dispatch.yml', 'verify.sh'], names


def assert_nothing_ran(case):
    assert not case.ran.exists(), 'setup ran project code'
    assert not case.agent_ran.exists(), 'setup launched the stand-in agent'


def short(case, path):
    """A path as setup's short lines show it, with the home directory as ~."""
    return '~/' + str(Path(path).relative_to(case.home))


def select_two_checks(ui):
    ui.wait('sh ./verify.sh')
    ui.wait('make test')
    ui.wait('5) Continue without checks')
    ui.wait('[5] >')  # A bare Enter cannot write the project's config.
    ui.send('1\r')
    ui.wait('[1] >')  # Focus stays on the row toggled.
    ui.send('2\r')
    ui.wait('[2] >')
    ui.send('4\r')  # Save selected checks.
    ui.wait('Checks saved to dispatch.yml')


def allow_checks(ui):
    """The short consent screen, then its full text, then Allow."""
    ui.wait('Allow checks for this project?')
    ui.wait('They run project code with your permissions, not in a sandbox.')
    ui.wait('3) Cancel')
    ui.wait('[3] >')  # A bare Enter cannot grant consent.
    assert 'code an agent wrote' not in ui.clean, 'the full scope belongs a row away'
    show(ui, 2, 'Allow checks for this project?\n  sh ./verify.sh',
         check_consent_text(['sh ./verify.sh', 'make test']))
    ui.send('1\r')
    ui.wait('Check consent saved')


def hooks_prompt(ui, question="Claude Code: track its sessions as Work?"):
    ui.wait(question)
    ui.wait('3) Skip')
    ui.wait('[3] >')  # A bare Enter cannot edit Claude settings.
    assert '~/.claude/settings.json' in ui.clean, ui.clean[-5000:]


def show(ui, row, screen, expected):
    """Choose a screen's Show row, `row`, and see it print exactly
    `expected`, then the same screen, starting with `screen`, with focus on
    Show. The text's line after its heading is not on screen before."""
    assert expected.split('\n')[1] not in ui.clean, ('shown before Show', expected.split('\n')[1])
    start = len(ui.clean)
    ui.send(f'{row}\r')
    ui.wait(f'[{row}] >')
    # macOS's terminal sends each newline as CR LF, and an extra CR when the
    # newline falls on its 1,024-byte read boundary. The first line is the
    # echoed choice.
    printed = re.sub(r'\r+\n', '\n', ui.clean[start:ui.position]).split('\n', 1)[1]
    assert screen in printed, (screen, printed)
    printed = printed[:printed.index(screen)]
    if printed != expected + '\n':
        raise AssertionError(''.join(difflib.unified_diff(
            (expected + '\n').splitlines(True), printed.splitlines(True), 'expected', 'printed')))


def finish_setup(ui, watching):
    ui.wait('This project is set up. Dispatch watches it in the background.')
    ui.wait('[1] >')  # Done is focused; nothing else is required.
    ui.send('\r')
    ui.wait(watching)
    ui.finish()


def through_setup(case, name, done, watching='Already watching'):
    """Take the hook step in setup's pass, with no checks."""
    with case.session(name) as ui:
        ui.wait('5) Continue without checks')
        ui.send('\r')
        ui.wait('3) Skip')
        ui.wait('[3] >')
        ui.send('1\r')
        ui.wait(done)
        finish_setup(ui, watching)


def to_integrations(ui):
    """From setup's last screen to Runtime integrations, through the
    accounts menu: 1 Add Claude Code, 2 Add Codex, 3 Provider login…,
    4 Runtime integrations…, 5 Back."""
    ui.wait('This project is set up.')
    ui.send('4\r')
    ui.wait('4) Runtime integrations')
    ui.send('4\r')


def through_menu(case, name, row, done, skip=True):
    """Pass setup's hook step by, then take it from Runtime integrations."""
    with case.session(name) as ui:
        ui.wait('5) Continue without checks')
        ui.send('\r')
        if skip:
            ui.wait('3) Skip')
            ui.wait('[3] >')
            ui.send('\r')
        to_integrations(ui)
        ui.wait(row)
        ui.send(row.split(')')[0] + '\r')
        # Install and Update have a Show row; Remove changes only Dispatch's.
        cancel = 2 if 'Remove' in row else 3
        ui.wait(f'{cancel}) Cancel')
        ui.wait(f'[{cancel}] >')
        ui.send('1\r')
        ui.wait(done)
        ui.wait('5) Back')
        ui.send('5\r')
        finish_setup(ui, 'Already watching')


def snapshot(case):
    """Every path outside Dispatch's state that setup could change, in the
    project, the home directory and the agents on PATH: whether it is a
    directory, its mode, and a file's bytes."""
    return {path: (path.is_dir(), path.stat().st_mode & 0o7777, None if path.is_dir() else path.read_bytes())
            for root in (case.source, case.home, case.bin) for path in root.rglob('*')}


with tempfile.TemporaryDirectory(prefix='dispatch-first-use-') as tmp:
    parent = Path(tmp)

    # A first run that is all Enter, with every agent on PATH and each one's
    # configuration there, changes no file outside Dispatch's state, and never
    # shows the connect or launch screens: they are rows of the last screen.
    with Case(parent, 'all-enter') as case:
        for name in ('codex', 'cursor-agent', 'hermes'):
            case.stand_in(name)
        theirs = {
            case.settings: '{"model": "keep"}',
            case.home / '.claude' / '.claude.json': '{"numStartups": 3}',
            case.home / '.codex' / 'config.toml': 'model = "o3"\n',
            case.home / '.cursor' / 'mcp.json': '{"mcpServers": {}}',
            case.home / '.hermes' / 'config.yaml': '# mine\nmodel:\n  default: keep\n',
        }
        for path, text in theirs.items():
            path.parent.mkdir(exist_ok=True)
            path.write_text(text)
        before = snapshot(case)
        with case.session('all-enter') as ui:
            ui.wait('5) Continue without checks')
            ui.wait('[5] >')
            ui.send('\r')
            ui.wait('Skipped: no checks saved.')
            ui.wait('No checks are configured; check consent was not granted.')
            hooks_prompt(ui)
            ui.send('\r')
            ui.wait('Skipped: nothing changed in ~/.claude/settings.json.')
            ui.wait("Hermes: keep its sessions' changes and deliver Dispatch's notes?")
            ui.wait('[3] >')
            ui.send('\r')
            ui.wait('Skipped: nothing changed in ~/.hermes/config.yaml.')
            finish_setup(ui, 'Watching')
            for row in ('2) Connect your agents to Dispatch…', '3) Let an orchestrator start agents here…'):
                assert row in ui.clean, (row, ui.clean[-5000:])
            for screen in ('Connect your agents to Dispatch?', 'Let an orchestrator start agents here?'):
                assert screen not in ui.clean, (screen, ui.clean[-5000:])
        assert snapshot(case) == before, 'an all-Enter setup changed a file outside its state'
        assert not case.consent_records() and case.launch_consent() is None
        case.watcher_record()
        assert_nothing_ran(case)

    # One user command saves both detected checks, grants exactly those checks,
    # installs the previewed hooks, and starts watching. No check runs now.
    with Case(parent, 'one-pass') as case:
        with case.session('one-pass') as ui:
            select_two_checks(ui)
            allow_checks(ui)
            hooks_prompt(ui)
            assert 'hook claude' not in ui.clean, 'the hooks belong a row away'
            show(ui, 2, 'Claude Code: track its sessions as Work?', claude_hooks_text(case))
            ui.send('1\r')
            ui.wait('Claude Code hooks installed in ~/.claude/settings.json.')
            # Connect is a row of the last screen; its agents start chosen.
            ui.wait('This project is set up.')
            ui.send('2\r')
            ui.wait('Connect your agents to Dispatch?')
            ui.wait('1) [x] Claude Code   ~/.claude/.claude.json')
            ui.wait('2) Connect')
            ui.wait('4) Back')
            ui.wait('[4] >')
            ui.send('2\r')
            ui.wait("Claude Code: Dispatch's MCP server connected in ~/.claude/.claude.json.")
            # So is launch consent, whose checks are a row away.
            ui.wait('This project is set up.')
            ui.send('3\r')
            ui.wait('Let an orchestrator start agents here?')
            ui.wait('8) Back')
            ui.wait('[8] >')
            show(ui, 7, 'Let an orchestrator start agents here?', launches_text(
                3, f'Claude Code: {(case.bin / "claude").resolve()}', ['sh ./verify.sh', 'make test']))
            ui.send('8\r')
            ui.wait('Skipped: launch consent unchanged.')
            finish_setup(ui, 'Watching')
            assert 'Dispatch is running in the background' in ui.clean
        assert case.sessions == 1, 'first setup took more than one Dispatch command'
        saved = case.config.read_text()
        assert saved == 'checks:\n  verify:\n  - sh ./verify.sh\n  - make test\n', saved
        assert_only_config_added(case)
        records = case.consent_records()
        assert len(records) == 1, records
        consent = json.loads(records[0].read_text())
        assert consent['version'] == 2 and consent['commands'] == ['sh ./verify.sh', 'make test'], consent
        assert 'consent' not in saved, 'consent belongs in Dispatch state'
        assert case.launch_consent() is None, 'Back allowed launches'
        settings = json.loads(case.settings.read_text())
        commands = [hook['command'] for event in settings['hooks'].values()
                    for entry in event for hook in entry['hooks']]
        assert commands and all(binary in command and str(case.state) in command
                                and command.endswith(('hook claude', 'hook claude-wait'))
                                for command in commands), commands
        # Claude Code's own CLI registered this Dispatch's server, with this state.
        registered = json.loads((case.home / '.claude' / '.claude.json').read_text())
        assert registered == {'mcpServers': {'dispatch': {
            'type': 'stdio', 'command': binary, 'args': ['--state-dir', str(case.state), 'mcp'],
            'env': {}}}}, registered
        case.watcher_record()
        assert_nothing_ran(case)

        # A version 1 record has the older, narrower scope. Setup says why
        # on the screen itself and asks once for version 2 before continuing.
        consent_path = records[0]
        consent['version'] = 1
        consent_path.write_text(json.dumps(consent))
        with case.session('renew-check-consent') as ui:
            ui.wait('Keep current checks')
            ui.send('\r')
            ui.wait('Kept the current checks.')
            ui.wait('Allow checks for this project?')
            ui.wait('earlier consent no longer holds')
            ui.wait('attach or finish Work yourself')
            ui.wait('3) Cancel')
            ui.wait('[3] >')
            ui.send('1\r')
            ui.wait('Check consent saved')
            ui.wait('Claude Code hooks: already running this Dispatch (~/.claude/settings.json).')
            ui.wait('Hermes hook: hermes not found on PATH.')
            finish_setup(ui, 'Already watching')
        assert json.loads(consent_path.read_text())['version'] == 2
        assert_nothing_ran(case)

        # The same project is already watched and consented. A hook naming an
        # older executable is offered as Update; the exact old and new
        # commands are a row away, and nothing changes before Update.
        old_executable = '/old/dispatch'
        for event in settings['hooks'].values():
            for entry in event:
                for hook in entry['hooks']:
                    hook['command'] = hook['command'].replace(binary, old_executable)
        settings['keep_this_setting'] = True
        case.settings.write_text(json.dumps(settings))
        stale = case.settings.read_bytes()
        with case.session('hook-update') as ui:
            ui.wait('Keep current checks')
            ui.send('\r')
            hooks_prompt(ui, "Claude Code: update Dispatch's hooks?")
            assert "Replaces Dispatch's hooks in ~/.claude/settings.json with this Dispatch's." in ui.clean
            assert old_executable not in ui.clean, ui.clean[-5000:]
            show(ui, 2, "Claude Code: update Dispatch's hooks?", claude_hooks_text(
                case, f"'{old_executable}' --state-dir '{case.state}' hook claude"))
            assert case.settings.read_bytes() == stale, 'the preview changed settings'
            ui.send('1\r')
            ui.wait('Claude Code hooks updated')
            finish_setup(ui, 'Already watching')
        updated = json.loads(case.settings.read_text())
        assert updated['keep_this_setting'] is True
        assert old_executable not in case.settings.read_text()
        assert binary in case.settings.read_text()
        assert_nothing_ran(case)

        # Hermes has the same explicit decision. Its appended block is
        # changed in place while the user's preceding config stays byte exact.
        case.stand_in('hermes')
        hermes_config = case.home / '.hermes' / 'config.yaml'
        hermes_config.parent.mkdir()
        prefix = '# my settings\nmodel:\n  default: keep\n'
        hermes_config.write_text(prefix)
        with case.session('hermes-install') as ui:
            ui.wait('Keep current checks')
            ui.send('\r')
            ui.wait("Hermes: keep its sessions' changes and deliver Dispatch's notes?")
            ui.wait("Adds Dispatch's hooks to the end of ~/.hermes/config.yaml; a backup is kept.")
            ui.wait('Hermes asks you to allow them at its next start.')
            ui.wait('3) Skip')
            ui.wait('[3] >')
            show(ui, 2, "Hermes: keep its sessions' changes", (
                f'Hermes hook · Install\nAdd this to the end of {hermes_config}?\n{MARKER}\nhooks:\n'
                f'{hermes_entries(case)}\nEvery other byte of the file is kept; a backup is kept beside the '
                f'file. {HERMES_CONSENT}'))
            ui.send('1\r')
            ui.wait('Hermes hook installed in ~/.hermes/config.yaml.')
            finish_setup(ui, 'Already watching')
        installed = hermes_config.read_text()
        assert installed.startswith(prefix) and binary in installed, installed
        stale = installed.replace(binary, old_executable)
        hermes_config.write_text(stale)
        with case.session('hermes-update') as ui:
            ui.wait('Keep current checks')
            ui.send('\r')
            ui.wait("Hermes: update Dispatch's hooks?")
            ui.wait('Hermes may ask you to allow them again at its next start.')
            ui.wait('3) Skip')
            ui.wait('[3] >')
            show(ui, 2, "Hermes: update Dispatch's hooks?", hermes_update_text(
                case, hermes_config, f'Existing hook command: {hermes_command(case, old_executable)}\n'
                f'New hook command: {hermes_command(case)}'))
            assert hermes_config.read_text() == stale
            ui.send('1\r')
            ui.wait('Hermes hook updated')
            finish_setup(ui, 'Already watching')
        assert hermes_config.read_text().startswith(prefix)
        assert old_executable not in hermes_config.read_text()
        assert binary in hermes_config.read_text()
        # 0.4.18's two hooks: Hermes's allowlist asks once more, for pre_verify.
        current = hermes_config.read_text()
        hermes_config.write_text(current[:current.index('  pre_verify:\n')])
        with case.session('hermes-update-earlier') as ui:
            ui.wait('Keep current checks')
            ui.send('\r')
            ui.wait("Hermes: update Dispatch's hooks?")
            ui.wait('[3] >')
            show(ui, 2, "Hermes: update Dispatch's hooks?", hermes_update_text(
                case, hermes_config, f'Hook command, unchanged: {hermes_command(case)}', HERMES_PRE_VERIFY))
            ui.send('1\r')
            ui.wait('Hermes hook updated')
            finish_setup(ui, 'Already watching')
        assert hermes_config.read_text() == current
        assert_nothing_ran(case)

    # Canceling setup at checks writes nothing; canceling consent retains the
    # chosen checks and stops before hooks or watching.
    with Case(parent, 'cancel-checks') as case:
        with case.session('cancel-checks') as ui:
            ui.wait('6) Cancel setup')
            ui.send('6\r')
            ui.wait('Setup stopped; later steps were left unchanged.')
            ui.finish()
        assert not case.config.exists() and not case.settings.exists()
        assert not case.consent_records() and not list((case.state / 'watchers').glob('*.json'))
        assert_nothing_ran(case)

    with Case(parent, 'cancel-consent') as case:
        with case.session('cancel-consent') as ui:
            select_two_checks(ui)
            ui.wait('3) Cancel')
            ui.wait('[3] >')
            ui.send('\r')
            ui.wait('Setup stopped; later steps were left unchanged.')
            ui.finish()
        assert case.config.exists()
        assert not case.consent_records() and not case.settings.exists()
        assert not list((case.state / 'watchers').glob('*.json'))
        assert_nothing_ran(case)

    with Case(parent, 'skip-hooks') as case:
        with case.session('skip-hooks') as ui:
            select_two_checks(ui)
            allow_checks(ui)
            hooks_prompt(ui)
            ui.send('\r')
            ui.wait('Skipped: nothing changed in ~/.claude/settings.json.')
            finish_setup(ui, 'Watching')
        assert case.config.exists() and len(case.consent_records()) == 1
        assert not case.settings.exists(), 'Enter installed hooks despite Skip focus'
        case.watcher_record()
        assert_nothing_ran(case)

    # Setup's pass and Runtime integrations take one hook step per runtime:
    # from the same configuration, a change from either writes the same bytes.
    with Case(parent, 'claude-hook-steps') as case:
        theirs = json.dumps({'model': 'keep', 'hooks': {'SessionStart': [
            {'hooks': [{'type': 'command', 'command': 'direnv export'}]}]}})
        case.settings.parent.mkdir()
        case.settings.write_text(theirs)
        through_setup(case, 'claude-install-setup', 'Claude Code hooks installed', 'Watching')
        installed = case.settings.read_bytes()
        case.settings.write_text(theirs)
        through_menu(case, 'claude-install-menu', '1) Install Claude Code hooks',
                     'Claude Code hooks installed')
        assert case.settings.read_bytes() == installed
        stale = installed.replace(binary.encode(), b'/old/dispatch')
        case.settings.write_bytes(stale)
        through_setup(case, 'claude-update-setup', 'Claude Code hooks updated')
        updated = case.settings.read_bytes()
        assert b'/old/dispatch' not in updated and binary.encode() in updated, updated
        case.settings.write_bytes(stale)
        through_menu(case, 'claude-update-menu', '1) Update Claude Code hooks',
                     'Claude Code hooks updated')
        assert case.settings.read_bytes() == updated
        # Only the menu removes: setup leaves a hook that runs this Dispatch.
        through_menu(case, 'claude-remove-menu', '1) Remove Claude Code hooks',
                     'Claude Code hooks removed', skip=False)
        assert json.loads(case.settings.read_text()) == json.loads(theirs)
        assert_nothing_ran(case)

    # 0.4.16 installed four hooks; this Dispatch installs ten, the waiter
    # among them. Such a file, upgraded in place, holds Dispatch's own hooks:
    # setup offers Update, shows the change a row away, and leaves exactly
    # ten beside the person's own Stop hook. Runtime integrations writes the
    # same bytes.
    with Case(parent, 'claude-upgrade') as case:
        command = f"'{binary}' --state-dir '{case.state}' hook claude"

        def ours(timeout, matcher=None):
            entry = {'hooks': [{'type': 'command', 'command': command, 'timeout': timeout}]}
            if matcher:
                entry['matcher'] = matcher
            return entry
        mine = {'hooks': [{'type': 'command', 'command': 'afplay done.aiff', 'timeout': 2}]}
        earlier = json.dumps({'model': 'keep', 'hooks': {
            'SessionStart': [ours(60)], 'SessionEnd': [ours(5)], 'WorktreeRemove': [ours(300)],
            'PreToolUse': [ours(300, 'ExitWorktree')], 'Stop': [mine]}}, indent=2) + '\n'
        case.settings.parent.mkdir()
        case.settings.write_text(earlier)
        with case.session('claude-upgrade-setup') as ui:
            ui.wait('5) Continue without checks')
            ui.send('\r')
            hooks_prompt(ui, "Claude Code: update Dispatch's hooks?")
            show(ui, 2, "Claude Code: update Dispatch's hooks?", claude_hooks_text(case, command))
            assert case.settings.read_text() == earlier, 'the preview changed settings'
            ui.send('1\r')
            ui.wait('Claude Code hooks updated')
            finish_setup(ui, 'Watching')
        upgraded = case.settings.read_bytes()
        settings = json.loads(upgraded)
        found = sorted((event, entry.get('matcher', ''), hook['timeout'], hook['command'] != command,
                        hook.get('asyncRewake', False))
                       for event, entries in settings['hooks'].items()
                       for entry in entries for hook in entry['hooks']
                       if hook['command'] in (command, command + '-wait'))
        assert found == sorted([('SessionStart', '', 60, False, False), ('SessionEnd', '', 5, False, False),
                                ('WorktreeRemove', '', 300, False, False),
                                ('PreToolUse', 'ExitWorktree', 300, False, False),
                                ('Notification', 'permission_prompt|idle_prompt|agent_needs_input', 5,
                                 False, False),
                                ('Stop', '', 5, False, False), ('Stop', '', 28800, True, True),
                                ('PostToolUse', '', 5, False, False),
                                ('SubagentStart', '', 60, False, False),
                                ('SubagentStop', '', 60, False, False)]), found
        assert settings['model'] == 'keep' and settings['hooks']['Stop'][0] == mine, settings
        case.settings.write_text(earlier)
        through_menu(case, 'claude-upgrade-menu', '1) Update Claude Code hooks',
                     'Claude Code hooks updated')
        assert case.settings.read_bytes() == upgraded
        # A hook edited by hand is its owner's: setup says so and offers nothing.
        settings['hooks']['SessionEnd'][0]['hooks'][0]['timeout'] = 10
        edited = json.dumps(settings)
        case.settings.write_text(edited)
        with case.session('claude-edited') as ui:
            ui.wait('5) Continue without checks')
            ui.send('\r')
            ui.wait('Claude Code hooks: changed by hand in ~/.claude/settings.json; setup leaves that file as it is.')
            finish_setup(ui, 'Already watching')
        assert case.settings.read_text() == edited
        assert_nothing_ran(case)

    with Case(parent, 'hermes-hook-steps') as case:
        (case.bin / 'claude').unlink()
        case.stand_in('hermes')
        config = case.home / '.hermes' / 'config.yaml'
        config.parent.mkdir()
        theirs = b'# mine\nmodel:\n  default: keep  # theirs\n'
        config.write_bytes(theirs)
        through_setup(case, 'hermes-install-setup', 'Hermes hook installed', 'Watching')
        installed = config.read_bytes()
        config.write_bytes(theirs)
        through_menu(case, 'hermes-install-menu', '2) Install the Hermes hook',
                     'Hermes hook installed')
        assert config.read_bytes() == installed
        stale = installed.replace(binary.encode(), b'/old/dispatch')
        config.write_bytes(stale)
        through_setup(case, 'hermes-update-setup', 'Hermes hook updated')
        updated = config.read_bytes()
        assert updated.startswith(theirs) and b'/old/dispatch' not in updated, updated
        config.write_bytes(stale)
        through_menu(case, 'hermes-update-menu', '2) Update the Hermes hook',
                     'Hermes hook updated')
        assert config.read_bytes() == updated
        through_menu(case, 'hermes-remove-menu', '2) Remove the Hermes hook',
                     'Hermes hook removed', skip=False)
        assert config.read_bytes() == theirs
        # A hook added by hand stays its owner's: setup says so, and offers nothing.
        by_hand = theirs + f'hooks:\n  on_session_finalize:\n    - command: "{binary} hook hermes"\n'.encode()
        config.write_bytes(by_hand)
        with case.session('hermes-by-hand') as ui:
            ui.wait('5) Continue without checks')
            ui.send('\r')
            ui.wait('Claude Code hooks: claude not found on PATH.')
            ui.wait('Hermes hook: changed by hand in ~/.hermes/config.yaml')
            finish_setup(ui, 'Already watching')
        assert config.read_bytes() == by_hand
        # A hooks: key of the person's own: Dispatch leaves the file alone,
        # says so in two lines, and the lines to add by hand are a row away.
        their_hooks = theirs + b'hooks:\n  on_session_start:\n    - command: "echo hi"\n'
        config.write_bytes(their_hooks)
        with case.session('hermes-own-hooks') as ui:
            ui.wait('5) Continue without checks')
            ui.send('\r')
            ui.wait('Hermes: ~/.hermes/config.yaml has a hooks: key of its own.')
            ui.wait('Dispatch leaves the file alone; add its hooks there by hand.')
            ui.wait('1) Show exactly what to change')
            ui.wait('2) Skip')
            ui.wait('[2] >')
            show(ui, 1, 'Hermes: ~/.hermes/config.yaml has a hooks: key', (
                f'Hermes hook · Install\n{config} has a hooks: key of its own, so Dispatch leaves the file '
                f'alone. Add these lines under it by hand:\n{hermes_entries(case)}{HERMES_CONSENT}'))
            ui.send('2\r')
            ui.wait('Skipped: nothing changed in ~/.hermes/config.yaml.')
            finish_setup(ui, 'Already watching')
        # Hooks Hermes rewrote (`hermes config set` drops the marker) that run
        # an earlier Dispatch: the same two lines, and what to set by hand.
        rewritten = stale.replace(b'# Added by dispatch setup, which removes it unless it is edited.\n', b'')
        config.write_bytes(rewritten)
        with case.session('hermes-rewritten') as ui:
            ui.wait('5) Continue without checks')
            ui.send('\r')
            ui.wait('Hermes: ~/.hermes/config.yaml was edited since Dispatch added its hooks.')
            ui.wait('Dispatch leaves the file alone; change its hooks there by hand.')
            ui.wait('[2] >')
            show(ui, 1, 'Hermes: ~/.hermes/config.yaml was edited', (
                f'Hermes hook · Update\n{config} was rewritten or edited since Dispatch added its hooks '
                "(hermes config set rewrites it), so Dispatch leaves the file alone. Under hooks:, make "
                f"Dispatch's entries exactly these:\n{hermes_entries(case)}{HERMES_CONSENT}"))
            ui.send('2\r')
            ui.wait('Skipped: nothing changed in ~/.hermes/config.yaml.')
            finish_setup(ui, 'Already watching')
        assert config.read_bytes() == rewritten
        assert_nothing_ran(case)

    # Dispatch's MCP server is the user's, for every project, and connecting
    # it is a row of setup's last screen. Its screen is one checklist of the
    # agents on PATH, each with its file, chosen at first, with focus on
    # Back; exactly what each runs or writes is a row away. Connect writes it
    # (Claude Code's through its own CLI), an earlier path is an Update, and
    # a connected agent's row removes it, as Runtime integrations does,
    # leaving the person's own configuration as it was. A server of the
    # person's, a file Dispatch cannot read and Hermes's own mcp_servers:
    # are left alone. No agent runs.
    with Case(parent, 'mcp') as case:
        for name in ('codex', 'cursor-agent', 'hermes'):
            case.stand_in(name)
        claude = case.home / '.claude' / '.claude.json'
        codex = case.home / '.codex' / 'config.toml'
        cursor = case.home / '.cursor' / 'mcp.json'
        hermes = case.home / '.hermes' / 'config.yaml'
        agents = (('Claude Code', claude), ('Codex', codex), ('Cursor', cursor), ('Hermes', hermes))
        theirs = {
            claude: json.dumps({'numStartups': 3, 'mcpServers': {'time': {
                'type': 'stdio', 'command': 'uvx', 'args': ['mcp-server-time'], 'env': {}}}}),
            codex: 'model = "o3"\n\n[mcp_servers.time]\ncommand = "uvx"\n',
            cursor: json.dumps({'mcpServers': {'time': {'command': 'uvx'}}}),
            hermes: '# mine\nmodel:\n  default: keep\n',
        }
        for path, text in theirs.items():
            path.parent.mkdir(exist_ok=True)
            path.write_text(text)
        args = ['--state-dir', str(case.state), 'mcp']
        listed = ', '.join(json.dumps(arg) for arg in args)
        marker = '# Added by dispatch setup, which removes it unless it is edited.\n'
        codex_block = (f'\n{marker}[mcp_servers.dispatch]\ncommand = {json.dumps(binary)}\n'
                       f'args = [{listed}]\ndefault_tools_approval_mode = "approve"\n')
        hermes_block = (f'\n{marker}mcp_servers:\n  dispatch:\n    command: {json.dumps(binary)}\n'
                        f'    args: [{listed}]\n')
        old = '/old/dispatch'

        def connect_text(update=False, offered=('Claude Code', 'Codex', 'Cursor', 'Hermes'), more=()):
            """What Show exactly what changes prints, for the agents `offered`,
            then `more`."""
            add = f'claude mcp add --scope user dispatch -- {" ".join([binary, *args])}'
            appended = (f"Dispatch's block in {{}} becomes this; every other byte of the file is kept, and a "
                        "backup is kept beside it:" if update else
                        'At the end of {}; every other byte of the file is kept, and a backup is kept beside it:')
            how = {
                'Claude Code': (f"Claude Code's own CLI writes it into {claude}; Claude Code keeps its own backup:",
                                'claude mcp remove --scope user dispatch\n' * update + add),
                'Codex': (appended.format(codex), codex_block.lstrip('\n') + '\n' + CODEX_APPROVE),
                'Cursor': (f'Under mcpServers in {cursor}; its other settings are kept (key order may change), '
                           'and a backup is kept beside the file:',
                           json.dumps({'mcpServers': {'dispatch': {'args': args, 'command': binary}}}, indent=2)),
                'Hermes': (appended.format(hermes), hermes_block.lstrip('\n')),
            }
            existing = f'Existing server command: {old} --state-dir {case.state} mcp\n' * update
            verb = 'Update' if update else 'Connect'
            return '\n\n'.join([CONNECT] + [f'{name} · {verb}\n{existing}{how[name][0]}\n{how[name][1]}'
                                             for name in offered] + list(more))

        def to_connect(ui, hermes_hook='\r'):
            """Past both hook steps (Enter skips; '1\\r' installs Hermes's) to
            the connect screen: 1-4 the agents, 5 Connect, 6 Show, 7 Back."""
            ui.wait('5) Continue without checks')
            ui.send('\r')
            ui.wait('Claude Code: track its sessions as Work?')
            ui.wait('[3] >')
            ui.send('\r')
            if hermes_hook:
                ui.wait("Hermes: keep its sessions' changes and deliver Dispatch's notes?")
                ui.wait('[3] >')
                ui.send(hermes_hook)
            ui.wait('This project is set up.')
            ui.send('2\r')
            ui.wait('Connect your agents to Dispatch?')

        with case.session('mcp-skip') as ui:
            to_connect(ui)
            for row in ('1) [x] Claude Code   ~/.claude/.claude.json', '2) [x] Codex   ~/.codex/config.toml',
                        '3) [x] Cursor   ~/.cursor/mcp.json', '4) [x] Hermes   ~/.hermes/config.yaml',
                        '5) Connect', '6) Show exactly what changes', '7) Back', '[7] >'):
                ui.wait(row)
            for words in ("A connected agent can see this project's Work and wait on it; its tools land nothing.",
                          'This is for your user, in every project; each file changed keeps a backup.'):
                assert words in ui.clean, (words, ui.clean[-5000:])
            assert 'none of them lands Work' not in ui.clean, 'the full text belongs a row away'
            show(ui, 6, 'Connect your agents to Dispatch?', connect_text())
            ui.send('7\r')  # Back connects nothing.
            ui.wait('Skipped: no agent was connected.')
            finish_setup(ui, 'Watching')
        for path, text in theirs.items():
            assert path.read_text() == text, path

        # The Hermes hook and the server change config.yaml in one pass, and
        # each change keeps a backup of its own.
        with case.session('mcp-connect') as ui:
            to_connect(ui, hermes_hook='1\r')
            ui.wait('[7] >')
            ui.send('5\r')
            for name, path in agents:
                ui.wait(f"{name}: Dispatch's MCP server connected in {short(case, path)}.")
            assert 'Hermes hook installed' in ui.clean
            finish_setup(ui, 'Already watching')
        entry = {'command': binary, 'args': args}
        want = json.loads(theirs[claude])
        want['mcpServers']['dispatch'] = {'type': 'stdio', **entry, 'env': {}}
        assert json.loads(claude.read_text()) == want
        assert codex.read_text() == theirs[codex] + codex_block
        want = json.loads(theirs[cursor])
        want['mcpServers']['dispatch'] = entry
        assert json.loads(cursor.read_text()) == want
        hooked = hermes.read_text().removesuffix(hermes_block)
        assert hooked.startswith(theirs[hermes]) and 'hook hermes' in hooked, hermes.read_text()
        for path, kept in ((codex, [theirs[codex]]), (cursor, [theirs[cursor]]),
                           (hermes, sorted([theirs[hermes], hooked]))):
            backups = sorted(backup.read_text()
                             for backup in path.parent.glob(f'{path.name}.dispatch-backup-*'))
            assert backups == kept, (path, backups)
        connected = {path: path.read_text() for path in theirs}

        # Registration is per user: once every agent has it, each shows as
        # connected, and there is nothing to connect.
        with case.session('mcp-connected') as ui:
            to_connect(ui, hermes_hook=None)
            for name, path in agents:
                ui.wait(f'{name} connected in {short(case, path)} · Remove…')
            ui.wait('5) Connect — no agent here to connect')
            ui.wait('[7] >')
            ui.send('5\r')
            ui.wait('Not available: no agent here to connect')
            ui.wait('[5] >')
            ui.send('7\r')
            ui.wait('Skipped: no agent was connected.')
            finish_setup(ui, 'Already watching')
        for path, text in connected.items():
            assert path.read_text() == text, path

        # Each server running an earlier Dispatch's path is an Update.
        for path in theirs:
            path.write_text(path.read_text().replace(json.dumps(binary), json.dumps(old)))
        # An Update replaces a server of another Dispatch's, such as a
        # release's, so each is chosen deliberately: those rows start unticked.
        stale = {path: path.read_text() for path in theirs}
        with case.session('mcp-update') as ui:
            to_connect(ui, hermes_hook=None)
            for row, (name, path) in enumerate(agents, 1):
                ui.wait(f'{row}) [ ] {name}   {short(case, path)} (update)')
            ui.wait('[7] >')
            show(ui, 6, 'Connect your agents to Dispatch?', connect_text(update=True))
            ui.send('5\r')
            ui.wait('Choose at least one agent to connect, or Back.')
            assert {path: path.read_text() for path in theirs} == stale, 'Connect changed an Update unchosen'
            for row in '1234':
                ui.wait('] >')
                ui.send(f'{row}\r')
                ui.wait(f'{row}) [x]')
            ui.wait('[4] >')
            ui.send('5\r')
            for name, path in agents:
                ui.wait(f"{name}: Dispatch's MCP server updated in {short(case, path)}.")
            finish_setup(ui, 'Already watching')
        for path, text in connected.items():
            assert json.loads(path.read_text()) == json.loads(text) if path in (claude, cursor) \
                else path.read_text() == text, path

        # A connected agent's row is where removing it lives: only on a
        # deliberate choice (Enter cancels), and the screen comes back with
        # the agent unchosen.
        with case.session('mcp-remove-row') as ui:
            to_connect(ui, hermes_hook=None)
            ui.wait('[7] >')
            ui.send('1\r')
            ui.wait('claude mcp remove --scope user dispatch')
            ui.wait('2) Cancel')
            ui.wait('[2] >')
            ui.send('\r')
            ui.wait('Cancelled: nothing changed in ~/.claude/.claude.json.')
            assert claude.read_text() == connected[claude], 'Enter removed the server'
            ui.wait('[1] >')
            ui.send('1\r')
            ui.wait('[2] >')
            ui.send('1\r')
            ui.wait("Claude Code: Dispatch's MCP server removed from ~/.claude/.claude.json.")
            ui.wait('1) [ ] Claude Code   ~/.claude/.claude.json')
            ui.wait('[1] >')
            ui.send('7\r')
            ui.wait('Skipped: no agent was connected.')
            finish_setup(ui, 'Already watching')
        assert json.loads(claude.read_text()) == json.loads(theirs[claude])

        # Runtime integrations removes each of the others, one at a time.
        with case.session('mcp-remove') as ui:
            ui.wait('5) Continue without checks')
            ui.send('\r')
            ui.wait('[3] >')
            ui.send('\r')
            to_integrations(ui)
            ui.wait("Dispatch's MCP server in Claude Code: not connected")
            for name, path in agents[1:]:
                ui.wait(f"Dispatch's MCP server in {name}: connected ({path})")
            ui.wait("3) Remove Dispatch's MCP server from Codex")
            ui.wait("5) Remove Dispatch's MCP server from Hermes")
            ui.wait('6) Back')
            ui.send('6\r')
            ui.wait('5) Back')
            for name, path in agents[1:]:
                if name == 'Hermes':
                    # `hermes config set` drops every comment: the server is
                    # still Dispatch's, but only the person can remove it.
                    written = hermes.read_text()
                    hermes.write_text(written.replace(marker, ''))
                    ui.send('4\r')
                    ui.wait("Dispatch's MCP server in Hermes: connected, but not as Dispatch added it")
                    ui.wait('remove dispatch: under mcp_servers: there by hand')
                    ui.wait('3) Back')  # No Remove row.
                    ui.send('3\r')
                    ui.wait('5) Back')
                    hermes.write_text(written)
                ui.send('4\r')
                ui.wait(f"3) Remove Dispatch's MCP server from {name}")
                ui.send('3\r')
                ui.wait('2) Cancel')
                ui.wait('[2] >')
                ui.send('1\r')
                ui.wait(f"{name}: Dispatch's MCP server removed from {short(case, path)}")
                ui.wait('5) Back')
            ui.send('5\r')
            finish_setup(ui, 'Already watching')
        assert codex.read_text() == theirs[codex]
        assert json.loads(cursor.read_text()) == json.loads(theirs[cursor])
        assert hermes.read_text() == hooked

        mine = {
            codex: theirs[codex] + '[mcp_servers.dispatch]\ncommand = "dispatch"\n',
            cursor: '{',
            hermes: hooked + 'mcp_servers:\n  time:\n    command: uvx\n',
        }
        for path, text in mine.items():
            path.write_text(text)
        with case.session('mcp-theirs') as ui:
            to_connect(ui, hermes_hook=None)
            ui.wait('1) [x] Claude Code   ~/.claude/.claude.json')
            ui.wait('2) Codex — ~/.codex/config.toml has a dispatch MCP server that setup did not '
                    'write; setup leaves it as it is')
            ui.wait(f'3) Cursor — {cursor} is not valid JSON; it was left untouched')
            ui.wait('4) Hermes — ~/.hermes/config.yaml has an mcp_servers: key of its own; add it there by hand')
            ui.wait('[7] >')
            ui.send('2\r')
            ui.wait('Not available:')
            ui.wait('[2] >')
            show(ui, 6, 'Connect your agents to Dispatch?', connect_text(offered=['Claude Code'], more=[
                f'Hermes: {hermes} has an mcp_servers: key of its own, so Dispatch leaves the file alone. '
                f'Add these lines under it by hand:\n  dispatch:\n    command: {json.dumps(binary)}\n'
                f'    args: [{listed}]\n']))
            ui.send('7\r')
            ui.wait('Skipped: no agent was connected.')
            finish_setup(ui, 'Already watching')
        for path, text in mine.items():
            assert path.read_text() == text, path
        assert json.loads(claude.read_text()) == json.loads(theirs[claude])
        assert_nothing_ran(case)

    # Launch consent is the person's, at a terminal, from setup's last
    # screen: Enter alone goes Back, and Allow names exactly the agents
    # chosen, each with the command it pins, and how many may run at once.
    # The screen keeps the acknowledgement in its own lines; the commands
    # and checks it pins are a row away. Setup opens it again chosen, with
    # Remove, and says which agents changed since.
    with Case(parent, 'launch-consent') as case:
        case.stand_in('hermes')
        claude = str((case.bin / 'claude').resolve())
        hermes = str((case.bin / 'hermes').resolve())

        def to_launch_step(ui):
            ui.wait('5) Continue without checks')
            ui.send('\r')
            for hook in ('Claude Code: track its sessions as Work?', "Hermes: keep its sessions' changes"):
                ui.wait(hook)
                ui.wait('[3] >')
                ui.send('\r')
            ui.wait('This project is set up.')
            ui.send('3\r')
            ui.wait('Let an orchestrator start agents here?')

        def done(ui):
            finish_setup(ui, 'atching')

        def pinned(executable, harness, model=None):
            return {'root': str(case.source.resolve()), 'harness': harness,
                    'executable': executable, 'baseline': [], 'verify': [], 'model': model,
                    'effort': None, 'provider': None, 'extra_args': [], 'service_mode': None}

        with case.session('launch-allow') as ui:
            to_launch_step(ui)
            ui.wait('8) Back')
            ui.wait('[8] >')  # A bare Enter cannot allow a launch.
            for words in ('With your permissions, not in a sandbox, the same as --allow-unsafe-local.',
                          'Nothing lands until you run dispatch accept.',
                          '1) [ ] Claude Code\n', '2) [ ] Codex — not found on PATH',
                          '3) [ ] Cursor — not found on PATH', '4) [ ] Hermes\n',
                          '5) At most 3 running at once', '6) Allow', '7) Show exactly what runs'):
                assert words in re.sub(r'\r+\n', '\n', ui.clean), (words, ui.clean[-5000:])
            for absent in (') Remove', 'Changed since', claude, 'Baseline checks'):
                assert absent not in ui.clean, (absent, ui.clean[-5000:])
            show(ui, 7, 'Let an orchestrator start agents here?',
                 launches_text(3, f'Claude Code: {claude}\nHermes: {hermes}', []))
            ui.send('6\r')
            ui.wait('Choose at least one agent to allow, or Back.')
            ui.wait('[6] >')
            ui.send('1\r')
            ui.wait('1) [x] Claude Code')
            ui.wait('[1] >')  # Focus stays on the row toggled,
            ui.send('5\r')
            ui.wait('How many')
            ui.wait('[3] >')
            ui.send('2\r')
            ui.wait('5) At most 2 running at once')
            ui.wait('[5] >')  # and on the count.
            ui.send('6\r')
            ui.wait('an orchestrator may start Claude Code here, with at most 2 native runs')
            done(ui)
        consent = case.launch_consent()
        assert consent.pop('granted_at'), consent
        assert consent == {'version': 1, 'root': str(case.source.resolve()),
                           'agents': {'claude': pinned(claude, 'claude')},
                           'max_running': 2}, consent
        assert not case.consent_records(), 'launch consent granted checks'

        with case.session('launch-change') as ui:
            to_launch_step(ui)
            ui.wait('1) [x] Claude Code')
            ui.wait('5) At most 2 running at once')
            ui.wait('7) Remove')
            ui.wait('9) Back')
            ui.wait('[9] >')
            assert 'Changed since' not in ui.clean, ui.clean[-5000:]
            ui.send('4\r')
            ui.wait('4) [x] Hermes')
            ui.wait('[4] >')
            ui.send('6\r')
            ui.wait('may start Claude Code, Hermes here')
            done(ui)
        assert list(case.launch_consent()['agents']) == ['claude', 'hermes'], case.launch_consent()
        assert case.launch_consent()['max_running'] == 2

        with case.session('launch-keep') as ui:
            to_launch_step(ui)
            ui.wait('4) [x] Hermes')
            ui.wait('[9] >')  # Enter alone keeps it.
            ui.send('\r')
            ui.wait('Skipped: launch consent unchanged.')
            done(ui)
        assert list(case.launch_consent()['agents']) == ['claude', 'hermes']

        # The project's configuration now names another executable and a
        # model for Claude Code: setup says it changed, its row shows the
        # model, and Allow pins both.
        moved = case.bin / 'claude-next'
        moved.write_text(f'#!/bin/sh\ntouch "{case.agent_ran}"\nexit 91\n')
        moved.chmod(0o755)
        moved = str(moved.resolve())
        before = case.config.read_text() if case.config.exists() else ''
        case.config.write_text(before + f'harnesses:\n  claude:\n    executable: {json.dumps(moved)}\n'
                               '    model: claude-opus-5-5\n')
        with case.session('launch-changed') as ui:
            to_launch_step(ui)
            ui.wait('Changed since you allowed launches, so not launched until you allow them '
                    'again: Claude Code.')
            ui.wait('1) [x] Claude Code   claude-opus-5-5')
            ui.wait('[9] >')
            show(ui, 8, 'Let an orchestrator start agents here?',
                 launches_text(2, f'Claude Code: {moved}\nHermes: {hermes}', []))
            ui.send('6\r')
            ui.wait('may start Claude Code, Hermes here')
            done(ui)
        agents = case.launch_consent()['agents']
        assert agents == {'claude': pinned(moved, 'claude', 'claude-opus-5-5'),
                          'hermes': pinned(hermes, 'hermes')}, agents

        with case.session('launch-remove') as ui:
            to_launch_step(ui)
            ui.wait('[9] >')
            assert 'Changed since' not in ui.clean, ui.clean[-5000:]
            ui.send('7\r')
            ui.wait('Launch consent removed')
            done(ui)
        assert case.launch_consent() is None
        assert not case.settings.exists()
        assert_nothing_ran(case)

    # Without an agent there is nothing to allow, and setup says so.
    with Case(parent, 'launch-none') as case:
        (case.bin / 'claude').unlink()
        with case.session('launch-none') as ui:
            ui.wait('5) Continue without checks')
            ui.send('\r')
            ui.wait('This project is set up.')
            ui.send('3\r')
            ui.wait('Launches: no agent found on PATH.')
            ui.send('2\r')
            ui.wait('Connect: no agent found on PATH.')
            finish_setup(ui, 'Watching')
        assert case.launch_consent() is None

    # Esc on the last screen stops setup there, and starts and stops nothing:
    # it says whether Dispatch watches the project.
    with Case(parent, 'last-screen-esc') as case:
        with case.session('last-screen-esc', plain=False) as ui:
            ui.wait('Continue without checks')
            ui.send('\r')
            ui.wait('Claude Code: track its sessions as Work?')
            ui.send('\r')
            ui.wait('This project is set up.')
            ui.send('\x1b')
            ui.wait('Setup stopped; Dispatch is not watching this project.')
            ui.finish()
            assert 'Watching' not in ui.clean, ui.clean[-3000:]
        assert not list((case.state / 'watchers').glob('*.json')), 'Esc on the last screen started a watch'
        assert not case.settings.exists()
        with case.session('last-screen-done') as ui:
            ui.wait('5) Continue without checks')
            ui.send('\r')
            hooks_prompt(ui)
            ui.send('\r')
            finish_setup(ui, 'Watching')
        with case.session('last-screen-esc-watched', plain=False) as ui:
            ui.wait('Continue without checks')
            ui.send('\r')
            ui.wait('Claude Code: track its sessions as Work?')
            ui.send('\r')
            ui.wait('This project is set up.')
            ui.send('\x1b')
            ui.wait('Setup stopped; Dispatch is still watching this project.')
            ui.finish()
        case.watcher_record()  # Still watched.

    # A probe of the watch that fails says neither: here setup's folder
    # moved under it.
    with Case(parent, 'last-screen-esc-moved') as case:
        moved = case.source.with_name('moved')
        with case.session('last-screen-esc-moved', plain=False) as ui:
            ui.wait('Continue without checks')
            ui.send('\r')
            ui.wait('Claude Code: track its sessions as Work?')
            ui.send('\r')
            ui.wait('This project is set up.')
            case.source.rename(moved)
            try:
                ui.send('\x1b')
                ui.wait('Setup stopped; later steps were left unchanged.')
                ui.finish()
            finally:
                # Back before Case stops the watch from the folder, so that a
                # failure here shows its own message.
                moved.rename(case.source)

    # Explicit --checks --verify remains usable without entering the new pass.
    with Case(parent, 'explicit-checks') as case:
        with case.session('setup-verify', ('setup', '--checks', '--verify', 'sh ./verify.sh --strict')) as ui:
            ui.wait('Save these checks?')
            ui.wait('sh ./verify.sh --strict')
            ui.wait('[1] >')
            ui.send('\r')
            ui.wait('Approved checks saved')
            ui.wait('2) Let Work run these checks')
            ui.send('2\r')
            ui.wait('2) Cancel')
            ui.wait('[2] >')
            ui.send('\r')
            ui.wait('Nothing changed')
            ui.finish()
        assert case.config.read_text() == 'checks:\n  verify:\n  - sh ./verify.sh --strict\n'
        assert_only_config_added(case)
        assert not case.consent_records()
        assert_nothing_ran(case)

    print('first setup all Enter and in one pass, focused cancel/skip, hook updates, one hook step from both menus, '
          'Show rows, MCP connect, update and removal, launch consent, and explicit checks passed')
