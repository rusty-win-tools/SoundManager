using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using System.Text.Json;
using Windows.System;

namespace RustyPreview;

public sealed partial class MainWindow
{
    private readonly StackPanel _mixer = new() { Spacing = 12 };
    private readonly StackPanel _outputs = new() { Spacing = 12 };
    private readonly StackPanel _quick = new() { Spacing = 12 };
    private readonly Grid _filters = new();
    private readonly TextBox _search = new() { PlaceholderText = "Find an app or PID", MinWidth = 160 };
    private readonly CheckBox _active = new() { Content = "Active only" };
    private readonly Grid _outputFilters = new();
    private readonly TextBox _outputSearch = new() { PlaceholderText = "Find an output", MinWidth = 160 };
    private readonly CheckBox _offline = new() { Content = "Include unavailable", IsChecked = true };
    private readonly TextBlock _outputCount = Caption("");
    private readonly List<(Border Card, string Name, bool Available)> _devices = [];
    private readonly List<Button> _undoActions = [];
    private readonly CheckBox _peaks = new() { Content = "Live peaks" };
    private readonly DispatcherTimer _meterTimer = new();
    private sealed class Strip(string name, bool master, bool playing)
    {
        public string Name { get; } = name;
        public bool Master { get; } = master;
        public bool Playing { get; set; } = playing;
        public required Border Panel { get; init; }
        public ProgressBar? Bar { get; init; }
        public TextBlock? Reading { get; init; }
        public Func<bool>? Editing { get; init; }
        public Action<JsonElement>? Update { get; init; }
        public Func<Task>? Mute { get; init; }
    }
    private readonly List<Strip> _strips = [];
    private readonly TextBlock _matchCount = Caption("");
    private JsonElement? _snapshot;
    private bool _mixBusy, _readingPeaks, _watchPaused, _focused = true;
    private int _mixerPage;
    private long _rescanAt, _readLevelsAt;
    private int _limit = 40;

    private static StackPanel MixerRow(params UIElement[] children)
    {
        var row = new StackPanel { Spacing = 10, Orientation = Orientation.Horizontal };
        foreach (var child in children) row.Children.Add(child);
        return row;
    }

    private static Grid MixerLine(FrameworkElement main, FrameworkElement end)
    {
        var line = new Grid { ColumnSpacing = 12 };
        line.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        line.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        Grid.SetColumn(end, 1);
        line.Children.Add(main);
        line.Children.Add(end);
        return line;
    }

    private static Border MixerCard(string title, string details, params UIElement[] commands)
    {
        var panel = new StackPanel { Spacing = 8 };
        var heading = Heading(title);
        heading.TextWrapping = TextWrapping.Wrap;
        panel.Children.Add(heading);
        panel.Children.Add(MixerNote(details));
        foreach (var command in commands) panel.Children.Add(command);
        return Card(panel);
    }

    private static TextBlock MixerNote(string text)
    {
        var note = Caption(text);
        note.TextWrapping = TextWrapping.Wrap;
        return note;
    }

    private void BuildPages()
    {
        AutomationProperties.SetName(_search, "Find a playback session");
        _filters.Children.Add(MixerLine(_search, MixerRow(_active, ActionButton("Show all", () =>
        {
            _search.Text = "";
            _active.IsChecked = false;
            FilterSessions();
            return Task.CompletedTask;
        }))));
        _search.TextChanged += (_, _) => FilterSessions();
        _active.Click += (_, _) => FilterSessions();
        AutomationProperties.SetName(_outputSearch, "Find a playback output");
        _outputFilters.Children.Add(MixerLine(_outputSearch, _offline));
        _outputSearch.TextChanged += (_, _) => FilterOutputs();
        _offline.Click += (_, _) => FilterOutputs();
        _peaks.Click += (_, _) => UpdateMeterState();
        ToolTipService.SetToolTip(_peaks, "Read live playback peaks only on this page. No audio is recorded.");
        _meterTimer.Tick += async (_, _) => await SampleMetersAsync();
        Activated += (_, args) =>
        {
            _focused = args.WindowActivationState != WindowActivationState.Deactivated;
            UpdateMeterState();
        };
        Task Showing(int page)
        {
            _mixerPage = page;
            UpdateMeterState();
            return Task.CompletedTask;
        }
        StackPanel Commands(int page)
        {
            var undo = ActionButton("Undo action", ReviewUndoAsync);
            _undoActions.Add(undo);
            return MixerRow(undo, ActionButton(page == 0 ? "Quick actions" : "Mixer", () =>
            {
                GoTo(page == 0 ? 2 : 0);
                return Task.CompletedTask;
            }));
        }
        AddPage("Mixer", "\uE767", new ScrollViewer { Content = _mixer }, () => Showing(0), Commands(0));
        AddPage("Outputs", "\uE7F5", new ScrollViewer { Content = _outputs }, () => Showing(1), Commands(1));
        AddPage("Quick actions", "\uE945", new ScrollViewer { Content = _quick }, () => Showing(2), Commands(2));
        var guide = new StackPanel { Spacing = 12 };
        guide.Children.Add(MixerCard("Edit, don’t reroute", "Connect to start on the media default when available. Select another output to edit it. The selection stays pinned through default changes and disconnections. Disconnect to stop reading levels and forget saved levels and undo."));
        guide.Children.Add(MixerCard("Playback and peaks", "One app can open several sessions. Check the PID and live peaks. Active means Windows reports a stream, not necessarily audible sound. A driver might report signal before mute or provide no meter. Peaks show −60 to 0 dBFS, not acoustic loudness. Nothing is recorded."));
        guide.Children.Add(MixerCard("Quick actions", "Solo mutes other sessions, never the selected one. Caps only reduce levels. All matching sessions count, even idle or filtered ones. Preview undo on the original output to reverse the last successful quick action, not individual changes."));
        guide.Children.Add(MixerCard("Keyboard", "F5 · Refresh\nCtrl+F · Find a session or output\nCtrl+M · Review master mute in Mixer\nCtrl+U · Review quick-action undo\nCtrl+B · Toggle navigation"));
        AddPage("Guide", "\uE946", new ScrollViewer { Content = guide }, () => Showing(3), Commands(3));
        CanClosePreviewAsync = () => Task.FromResult(!_mixBusy);
        AddAccelerator(VirtualKey.F5, VirtualKeyModifiers.None, async () =>
        {
            if (_snapshot != null) await GuardAsync(RefreshMixerAsync);
        });
        AddAccelerator(VirtualKey.F, VirtualKeyModifiers.Control, () =>
        {
            if (_snapshot == null) return;
            if (_mixerPage == 1) { _outputSearch.Focus(FocusState.Keyboard); return; }
            GoTo(0);
            _search.Focus(FocusState.Keyboard);
        });
        AddAccelerator(VirtualKey.U, VirtualKeyModifiers.Control, async () =>
        {
            await GuardAsync(ReviewUndoAsync);
        });
        AddAccelerator(VirtualKey.M, VirtualKeyModifiers.Control, async () =>
        {
            if (_mixerPage == 0 && _strips.Find(s => s.Master)?.Mute is { } toggle)
                await GuardAsync(toggle);
        });
        ShowMixer(null);
    }

    private async Task ReviewUndoAsync()
    {
        if (_snapshot is not { } state) return;
        if (!state.GetProperty("canUndo").GetBoolean())
        {
            Notify(state.GetProperty("undo").GetString() is { } undo
                ? $"Select the original output to undo: {undo}." : "No quick action to undo.");
            return;
        }
        try
        {
            await ReviewMixerAsync(new { op = "preview", action = "undo", revision = state.GetProperty("revision").GetUInt64() });
        }
        finally { DispatcherQueue.TryEnqueue(RefreshUndoActions); }
    }

    private void RefreshUndoActions()
    {
        bool available = _snapshot?.GetProperty("canUndo").GetBoolean() == true;
        foreach (var button in _undoActions)
        {
            button.IsEnabled = available;
            ToolTipService.SetToolTip(button, _snapshot?.GetProperty("undo").GetString() ?? "No quick action to undo");
        }
    }

    partial void OnPreviewClosed()
    {
        _watchPaused = true;
        _meterTimer.Stop();
    }

    private async Task MixerWorkAsync(Func<Task> work)
    {
        if (_mixBusy) return;
        _mixBusy = true;
        try { await work(); }
        finally { _mixBusy = false; }
    }

    private Task ConnectPlaybackAsync() => MixerWorkAsync(async () =>
    {
        if (!await ConfirmAsync("Read Windows playback controls?",
            "Automatically refresh local output names, playback sessions, app names, PIDs and volume settings until disconnect or exit. Live peak levels are optional. No microphone, recording or changes without confirmation.",
            "Connect")) return;
        ShowMixer(await CallAsync(new { op = "connect", consent = true }));
    });

    private Task RefreshMixerAsync() => MixerWorkAsync(async () =>
        ShowMixer(await CallAsync(new { op = "refresh" })));

    private Task DisconnectAsync() => MixerWorkAsync(async () =>
    {
        if (_snapshot is { } state &&
            (state.GetProperty("saved").GetString() != null || state.GetProperty("undo").GetString() != null) &&
            !await ConfirmAsync("Disconnect and forget levels?",
                "Remembered levels and quick-action undo will be lost. Windows playback settings will stay as they are.", "Disconnect")) return;
        await CallAsync(new { op = "disconnect" });
        _peaks.IsChecked = false;
        ShowMixer(null);
    });

    private void ShowMixer(JsonElement? state)
    {
        _meterTimer.Stop();
        _strips.Clear();
        _devices.Clear();
        _watchPaused = false;
        _rescanAt = Environment.TickCount64 + 3000;
        _snapshot = state;
        RefreshUndoActions();
        foreach (var page in new[] { _mixer, _outputs, _quick })
        {
            page.Children.Clear();
            if (state is not { } data)
            {
                page.Children.Add(MixerCard("Manage playback on this PC",
                    "Choose a Windows output, mix individual apps and review changes before applying. Nothing is read until you connect.",
                    ActionButton("Connect to playback", ConnectPlaybackAsync, true)));
                continue;
            }
            var selected = Heading(data.GetProperty("selected").GetString() ?? "No connected playback output");
            selected.TextWrapping = TextWrapping.Wrap;
            page.Children.Add(MixerLine(selected, MixerRow(
                ActionButton("Refresh", RefreshMixerAsync), ActionButton("Disconnect", DisconnectAsync))));
            if (page != _outputs && data.GetProperty("editingOnly").GetBoolean())
                page.Children.Add(MixerNote($"Editing only. Windows media default: {data.GetProperty("mediaDefault").GetString() ?? "Unavailable"}."));
            if (data.GetProperty("warnings").GetString() is { Length: > 0 } warning)
                page.Children.Add(new InfoBar { IsOpen = true, Severity = InfoBarSeverity.Warning, Message = warning });
        }
        if (state is not { } snapshot) return;
        var revision = snapshot.GetProperty("revision").GetUInt64();
        _outputs.Children.Add(MixerNote("Selecting a device pins its mixer. It does not route sound or change your Windows defaults."));
        _outputs.Children.Add(_outputFilters);
        _outputs.Children.Add(_outputCount);
        int deviceNumber = 0;
        foreach (var device in snapshot.GetProperty("outputs").EnumerateArray())
        {
            int index = deviceNumber++;
            bool current = device.GetProperty("selected").GetBoolean();
            var choose = ActionButton(current ? "Selected" : "Open mixer", () => MixerWorkAsync(async () =>
            {
                ShowMixer(await CallAsync(new { op = "select", revision, index }));
                _search.Text = "";
                _active.IsChecked = false;
                FilterSessions();
                GoTo(0);
            }));
            bool available = device.GetProperty("available").GetBoolean();
            choose.IsEnabled = !current && available;
            string name = device.GetProperty("name").GetString() ?? "Playback output";
            var card = MixerCard(name, device.GetProperty("details").GetString() ?? "", choose);
            _outputs.Children.Add(card);
            _devices.Add((card, name, available));
        }
        FilterOutputs();
        if (!snapshot.GetProperty("active").GetBoolean())
        {
            foreach (var page in new[] { _mixer, _quick })
                page.Children.Add(MixerCard("Output unavailable", "Reconnect the selected output or choose another device.",
                    ActionButton("Choose output", () => { GoTo(1); return Task.CompletedTask; })));
            UpdateMeterState();
            return;
        }

        _mixer.Children.Add(MixerNote("Adjust a level, then choose Set to review. Mute is independent. Sessions refresh automatically while no level is being edited."));
        _mixer.Children.Add(MixerRow(_peaks, ActionButton("Choose output", () => { GoTo(1); return Task.CompletedTask; })));
        int trackNumber = 0;
        foreach (var track in snapshot.GetProperty("tracks").EnumerateArray())
        {
            int index = trackNumber++;
            bool master = track.GetProperty("master").GetBoolean();
            string label = track.GetProperty("label").GetString() ?? "Session";
            bool playing = track.GetProperty("playing").GetBoolean();
            var strip = PlaybackStrip(track, master, label, index, revision, playing);
            _strips.Add(strip);
            if (master) _mixer.Children.Add(strip.Panel);
        }
        _mixer.Children.Add(Heading("App sessions"));
        _mixer.Children.Add(_filters);
        _mixer.Children.Add(_matchCount);
        foreach (var session in _strips.Where(s => !s.Master)) _mixer.Children.Add(session.Panel);
        FilterSessions();
        BuildQuickActions(snapshot, revision);
        UpdateMeterState();
    }

    private Strip PlaybackStrip(JsonElement track, bool master, string label, int index, ulong revision, bool playing)
    {
        if (track.GetProperty("error").GetString() is { } error)
            return new(label, master, playing) { Panel = MixerCard(label, error) };
        var meter = new ProgressBar { Minimum = -60, Maximum = 0, Value = -60, VerticalAlignment = VerticalAlignment.Center };
        AutomationProperties.SetName(meter, $"{label} playback peak in dBFS");
        ToolTipService.SetToolTip(meter, "Windows can report a peak before volume or mute. No audio is recorded.");
        var reading = Caption("No meter");
        reading.MinWidth = 90;
        bool muted = track.GetProperty("muted").GetBoolean();
        int level = track.GetProperty("volume").GetInt32();
        string masterDetails = track.GetProperty("channels").ToString() switch
        {
            "1" => "Mono", "2" => "Stereo", "" => "Master output", var count => $"{count} channels"
        };
        string Details() => $"{(master ? masterDetails : playing ? "Active" : "Idle")}  ·  {level}%  ·  {(muted ? "Muted" : "Unmuted")}";
        var status = MixerNote(Details());
        var slider = new Slider { Minimum = 0, Maximum = 100, StepFrequency = 1, Value = level };
        AutomationProperties.SetName(slider, $"{label} volume");
        var number = new NumberBox { Minimum = 0, Maximum = 100, Value = level, Width = 84 };
        AutomationProperties.SetName(number, $"{label} volume percent");
        var set = ActionButton("Set", () => ReviewMixerAsync(new
        {
            op = "preview", action = "level", revision, index, percent = (int)slider.Value
        }), true);
        AutomationProperties.SetName(set, $"Review {label} volume");
        set.IsEnabled = false;
        slider.ValueChanged += (_, _) =>
        {
            number.Value = slider.Value;
            set.IsEnabled = slider.Value != level;
        };
        number.ValueChanged += (_, args) =>
        {
            if (!double.IsFinite(args.NewValue)) { number.Value = slider.Value; return; }
            slider.Value = Math.Round(args.NewValue);
            if (number.Value != slider.Value) number.Value = slider.Value;
        };
        Task Toggle() => ReviewMixerAsync(new
        {
            op = "preview", action = "mute", revision, index, mute = !muted
        });
        var mute = ActionButton(muted ? "Unmute" : "Mute", Toggle);
        AutomationProperties.SetName(mute, $"{mute.Content} {label}");
        var buttons = MixerRow(mute);
        if (master)
            buttons.Children.Add(ActionButton("Quiet", () => ReviewMixerAsync(new { op = "preview", action = "quiet", revision })));
        else
        {
            var solo = ActionButton("Solo", () => ReviewMixerAsync(new { op = "preview", action = "solo", revision, index }));
            AutomationProperties.SetName(solo, $"Mute other apps except {label}");
            buttons.Children.Add(solo);
        }
        var panel = new StackPanel { Spacing = 8 };
        var name = Heading(label);
        name.TextWrapping = TextWrapping.Wrap;
        panel.Children.Add(MixerLine(name, buttons));
        panel.Children.Add(status);
        panel.Children.Add(MixerLine(slider, MixerRow(number, set)));
        panel.Children.Add(MixerLine(meter, reading));
        bool Editing() => slider.Value != level || number.FocusState != FocusState.Unfocused;
        return new(label, master, playing)
        {
            Panel = Card(panel), Bar = meter, Reading = reading, Editing = Editing, Mute = Toggle,
            Update = sample =>
            {
                bool editing = Editing();
                int now = sample.GetProperty("volume").GetInt32();
                bool quiet = sample.GetProperty("muted").GetBoolean();
                bool active = sample.GetProperty("playing").GetBoolean();
                if (level != now || quiet != muted || active != playing)
                {
                    level = now;
                    muted = quiet;
                    playing = active;
                    if (!editing) slider.Value = level;
                    set.IsEnabled = slider.Value != level;
                    status.Text = Details();
                    mute.Content = muted ? "Unmute" : "Mute";
                    AutomationProperties.SetName(mute, $"{mute.Content} {label}");
                }
            }
        };
    }

    private void FilterOutputs()
    {
        int count = 0;
        foreach (var device in _devices)
        {
            bool visible = (_offline.IsChecked == true || device.Available)
                && device.Name.Contains(_outputSearch.Text.Trim(), StringComparison.CurrentCultureIgnoreCase);
            device.Card.Visibility = ShowIf(visible);
            if (visible) count++;
        }
        _outputCount.Text = _devices.Count == 0 ? "No outputs found. Connect a playback device and refresh."
            : count == 0 ? "No matches. Clear the search or include unavailable devices."
            : $"{count} of {_devices.Count} outputs  ·  {_devices.Count(d => d.Available)} ready";
    }

    private void FilterSessions()
    {
        int matches = 0;
        int total = 0;
        foreach (var session in _strips.Where(s => !s.Master))
        {
            total++;
            bool visible = (_active.IsChecked != true || session.Playing)
                && session.Name.Contains(_search.Text.Trim(), StringComparison.CurrentCultureIgnoreCase);
            session.Panel.Visibility = ShowIf(visible);
            if (visible) matches++;
        }
        _matchCount.Text = total == 0 ? "No app sessions yet. Start playback on this output and refresh."
            : matches == 0 ? "No matches. Clear search or show idle sessions." : $"{matches} of {total} sessions";
    }

    private void BuildQuickActions(JsonElement snapshot, ulong revision)
    {
        _quick.Children.Add(MixerNote("Quick actions include idle and filtered sessions. Preview every change before applying it to Windows."));
        _quick.Children.Add(MixerCard("Quiet", "Lower the master level to at most 20%. This never unmutes.",
            ActionButton("Preview quiet", () => ReviewMixerAsync(new { op = "preview", action = "quiet", revision }))));
        var cap = new Slider { Minimum = 1, Maximum = 99, StepFrequency = 1, Value = _limit, Header = $"App cap: {_limit}%" };
        cap.ValueChanged += (_, _) => { _limit = (int)cap.Value; cap.Header = $"App cap: {_limit}%"; };
        _quick.Children.Add(MixerCard("App volumes", "Cap levels without raising quieter apps or mute every session except the master.", cap,
            MixerRow(ActionButton("Preview cap", () => ReviewMixerAsync(new { op = "preview", action = "limit", revision, percent = _limit })),
                ActionButton("Preview mute all", () => ReviewMixerAsync(new { op = "preview", action = "muteApps", revision })))));
        string? saved = snapshot.GetProperty("saved").GetString();
        var restore = ActionButton("Preview restore", () => ReviewMixerAsync(new { op = "preview", action = "restore", revision }));
        restore.IsEnabled = snapshot.GetProperty("canRestore").GetBoolean();
        _quick.Children.Add(MixerCard("Remember levels", (saved ?? "No levels remembered") +
            ". Only matching sessions on the same output are restored. Mute is not saved. Forgotten on disconnect or exit.",
            MixerRow(ActionButton(saved == null ? "Remember" : "Replace", () => MixerWorkAsync(async () =>
            {
                if (saved != null && !await ConfirmAsync("Replace remembered levels?", saved, "Replace")) return;
                ShowMixer(await CallAsync(new { op = "remember", revision, replace = saved != null }));
                Notify("Current levels remembered.", InfoBarSeverity.Success);
            })), restore)));
        string? undo = snapshot.GetProperty("undo").GetString();
        var revert = ActionButton("Preview undo", () => ReviewMixerAsync(new { op = "preview", action = "undo", revision }));
        revert.IsEnabled = snapshot.GetProperty("canUndo").GetBoolean();
        _quick.Children.Add(MixerCard("Undo quick action", undo ?? "No quick action to undo. Individual level and mute changes are not included.", revert));
    }

    private Task ReviewMixerAsync(object request) => MixerWorkAsync(async () =>
    {
        var preview = await CallAsync(request);
        var revision = _snapshot?.GetProperty("revision").GetUInt64();
        bool apply = false;
        try { apply = await ConfirmMixerAsync(preview); }
        finally
        {
            if (!apply) await CallAsync(new { op = "cancel", revision });
        }
        if (!apply) return;
        var report = await CallAsync(new { op = "apply", revision, ticket = preview.GetProperty("ticket").GetUInt64(), consent = true });
        ShowMixer(await CallAsync(new { op = "refresh" }));
        int skipped = report.GetProperty("skipped").GetInt32();
        string detail = report.TryGetProperty("problem", out var problem) ? problem.GetString() ?? "" : "";
        Notify($"Changed {report.GetProperty("changed")} controls. Skipped {skipped}. {detail}",
            skipped > 0 ? InfoBarSeverity.Warning : InfoBarSeverity.Success);
    });

    private async Task<bool> ConfirmMixerAsync(JsonElement preview)
    {
        if (hostClosing || hostDialog || hostCheckingClose) return false;
        hostDialog = true;
        try
        {
            var details = new StackPanel { Spacing = 10 };
            details.Children.Add(MixerNote(preview.GetProperty("summary").GetString() ?? ""));
            if (preview.GetProperty("louder").GetBoolean())
                details.Children.Add(new InfoBar { Severity = InfoBarSeverity.Warning, IsOpen = true, IsClosable = false,
                    Message = "This can raise the volume or unmute playback." });
            if (preview.TryGetProperty("changes", out var changes))
            {
                var list = new StackPanel { Spacing = 6 };
                foreach (var change in changes.EnumerateArray()) list.Children.Add(MixerNote(change.GetString() ?? ""));
                var scroll = new ScrollViewer { MaxHeight = 196, Content = list };
                AutomationProperties.SetName(scroll, "Controls affected");
                details.Children.Add(scroll);
            }
            details.Children.Add(MixerNote("Windows can retain these changes after exit. Changed or ended sessions are skipped."));
            var dialog = new ContentDialog
            {
                XamlRoot = Root.XamlRoot, RequestedTheme = Root.RequestedTheme,
                Title = preview.GetProperty("title").GetString() ?? "Review playback change",
                Content = details, PrimaryButtonText = "Apply to Windows", CloseButtonText = "Cancel",
                DefaultButton = ContentDialogButton.Close
            };
            return await dialog.ShowAsync() == ContentDialogResult.Primary;
        }
        finally { hostDialog = false; }
    }

    private void UpdateMeterState()
    {
        bool enabled = _peaks.IsChecked == true && _mixerPage == 0;
        foreach (var strip in _strips)
        {
            if (strip is { Bar: { } bar, Reading: { } reading })
                bar.Visibility = reading.Visibility = ShowIf(enabled);
        }
        _meterTimer.Interval = TimeSpan.FromMilliseconds(enabled && _focused ? 80 : _mixerPage == 0 ? 400 : 2000);
        if (_snapshot != null && !_watchPaused && _mixerPage != 3) _meterTimer.Start();
        else _meterTimer.Stop();
    }

    private async Task SampleMetersAsync()
    {
        if (_mixBusy || _watchPaused || _readingPeaks || _snapshot is not { } state ||
            AppWindow.Presenter is OverlappedPresenter { State: OverlappedPresenterState.Minimized }) return;
        _readingPeaks = true;
        try
        {
            var revision = state.GetProperty("revision").GetUInt64();
            long now = Environment.TickCount64;
            bool rescan = now >= _rescanAt && !_strips.Any(s => s.Editing?.Invoke() == true);
            bool levels = rescan || now >= _readLevelsAt;
            bool peaks = _peaks.IsChecked == true && _mixerPage == 0;
            var result = await CallAsync(new { op = "watch", revision, rescan, levels, peaks, consent = peaks });
            if (_snapshot?.GetProperty("revision").GetUInt64() != revision) return;
            if (rescan) _rescanAt = now + 3000;
            if (levels) _readLevelsAt = now + 240;
            if (result.GetProperty("snapshot") is { ValueKind: JsonValueKind.Object } updated) ShowMixer(updated);
            var samples = result.GetProperty("levels");
            bool refreshFilter = false;
            for (int i = 0; i < _strips.Count; i++)
            {
                var strip = _strips[i];
                var sample = samples[i];
                strip.Update?.Invoke(sample);
                bool playing = sample.GetProperty("playing").GetBoolean();
                refreshFilter |= strip.Playing != playing;
                strip.Playing = playing;
                if (!peaks || strip is not { Bar: { } bar, Reading: { } reading }) continue;
                var peak = sample.GetProperty("peak");
                bool valid = peak.ValueKind == JsonValueKind.Number;
                double db = valid ? peak.GetDouble() : -60;
                bar.Value = db;
                bar.ShowError = db > -1;
                bar.ShowPaused = db > -6 && db <= -1;
                reading.Text = valid ? $"{(db <= -60 ? "≤ " : "")}{db:0} dBFS" : "No meter";
            }
            if (refreshFilter) FilterSessions();
        }
        catch (Exception ex)
        {
            _watchPaused = true;
            UpdateMeterState();
            Notify($"Mixer updates paused. Use Refresh to retry. {ex.Message}", InfoBarSeverity.Warning);
        }
        finally { _readingPeaks = false; }
    }
}
