// Training: the trigger, the catalog release, the run, the local attempt, the pause, the accept rule and the swap.
module training {
  /// Where the current run trains.
  type Run = Idle | Local

  /// A step of the model. A done step has the accuracy of the new model.
  type Event = Init | Change | Release | AutoStart | VoiceStart | LocalDone(int) | LocalFail

  /// The change count that starts a run.
  pure val MIN = 2

  /// The accuracies of a model.
  pure val ACC = Set(0, 1, 2)

  /// The largest drop of the accuracy that a new model can have: one level of `ACC`.
  pure val MARGIN = 1

  /// The change count.
  var changes: int

  /// The changes since the run started.
  var during: int

  /// The catalog hash of the training state differs from that of `intents.toml`.
  var stale: bool

  /// Where the current run trains.
  var runState: Run

  /// Jarvis has released its models for the local attempt.
  var paused: bool

  /// The number of started runs.
  var starts: int

  /// The number of ended runs.
  var ends: int

  /// The accuracy of the installed model.
  var modelAcc: int

  /// `modelAcc` before the last step.
  var prevAcc: int

  /// The swaps, as the old and the new accuracy.
  var swaps: List[(int, int)]

  /// The last step.
  var lastAction: Event

  /// Sets the history of step `e`.
  action record(e: Event): bool = all {
    prevAcc' = modelAcc,
    lastAction' = e,
  }

  /// No run and no changes. The installed model has the lowest accuracy.
  action init = all {
    changes' = 0,
    during' = 0,
    stale' = false,
    runState' = Idle,
    paused' = false,
    starts' = 0,
    ends' = 0,
    modelAcc' = 0,
    prevAcc' = 0,
    swaps' = List(),
    lastAction' = Init,
  }

  /// A new action mark.
  action change = all {
    record(Change),
    changes' = changes + 1,
    during' = if (runState != Idle) during + 1 else during,
    stale' = stale,
    runState' = runState,
    paused' = paused,
    starts' = starts,
    ends' = ends,
    modelAcc' = modelAcc,
    swaps' = swaps,
  }

  /// A release with other intents or seed examples restarts Jarvis between runs, after an accepted run.
  action release = all {
    runState == Idle,
    swaps.length() > 0,
    record(Release),
    stale' = true,
    changes' = changes,
    during' = during,
    runState' = runState,
    paused' = paused,
    starts' = starts,
    ends' = ends,
    modelAcc' = modelAcc,
    swaps' = swaps,
  }

  /// Starts a run with a local attempt and pauses Jarvis.
  action start(e: Event): bool = all {
    runState == Idle,
    record(e),
    runState' = Local,
    paused' = true,
    starts' = starts + 1,
    during' = 0,
    stale' = stale,
    changes' = changes,
    ends' = ends,
    modelAcc' = modelAcc,
    swaps' = swaps,
  }

  /// The change count reaches `MIN`, or the catalog is stale.
  action autoStart = all {
    changes >= MIN or stale,
    start(AutoStart),
  }

  /// A voice request starts a run at any count.
  action voiceStart = start(VoiceStart)

  /// Ends the run with a new model of accuracy `a`: swaps when it is at most `MARGIN` lower, and keeps only the changes made during the run.
  action finish(a: int): bool = all {
    swaps' = if (a + MARGIN >= modelAcc) swaps.append((modelAcc, a)) else swaps,
    modelAcc' = if (a + MARGIN >= modelAcc) a else modelAcc,
    runState' = Idle,
    ends' = ends + 1,
    changes' = during,
    during' = during,
    stale' = false,
    starts' = starts,
  }

  /// Ends the run with a failure. The model, the change count and `stale` stay.
  action failRun = all {
    runState' = Idle,
    ends' = ends + 1,
    changes' = changes,
    during' = during,
    stale' = stale,
    starts' = starts,
    modelAcc' = modelAcc,
    swaps' = swaps,
  }

  /// The local attempt gives a model of accuracy `a`.
  action localDone(a: int): bool = all {
    runState == Local,
    record(LocalDone(a)),
    paused' = false,
    finish(a),
  }

  /// The local attempt fails, and the run ends with a failure.
  action localFail = all {
    runState == Local,
    record(LocalFail),
    paused' = false,
    failRun,
  }

  /// Any enabled event.
  action step = {
    nondet a = ACC.oneOf()
    any {
      change,
      release,
      autoStart,
      voiceStart,
      localDone(a),
      localFail,
    }
  }

  /// At most one run occurs at a time.
  val OneRun = starts - ends <= 1

  /// A swap never installs a model more than `MARGIN` lower.
  val SwapWithinMargin = swaps.foldl(true, (ok, s) => ok and s._2 + MARGIN >= s._1)

  /// After a run, the count holds only the changes made during the run, and the catalog is not stale.
  val CountResetsAfterRun = match lastAction {
    | LocalDone(_) => changes == during and not(stale)
    | _ => true
  }

  /// A failed run keeps the installed model.
  val FailureKeepsModel = lastAction == LocalFail implies modelAcc == prevAcc

  /// Jarvis pauses only for a local attempt.
  val PauseOnlyLocal = paused == (runState == Local)

  /// The invariants that `just quint` checks.
  val allInvariants = OneRun and SwapWithinMargin and CountResetsAfterRun and FailureKeepsModel and PauseOnlyLocal

  /// A rejected run keeps the model and counts only the changes made during it.
  run ac_13_4_3_rejected_run_resets_count = init
    .then(voiceStart)
    .then(localDone(2))
    .then(change)
    .then(change)
    .then(autoStart)
    .then(change)
    .then(localDone(0))
    .expect(all {
      modelAcc == 2,
      swaps == List((0, 2)),
      changes == 1,
    })

  /// A run one level below the model swaps, and a run two levels below it does not.
  run ac_13_13_4_drop_within_margin_swaps = init
    .then(voiceStart)
    .then(localDone(2))
    .then(voiceStart)
    .then(localDone(0))
    .expect(modelAcc == 2)
    .then(voiceStart)
    .then(localDone(1))
    .expect(all {
      modelAcc == 1,
      swaps == List((0, 2), (2, 1)),
    })

  /// A release after an accepted run starts a run at the change count 0, and its end stops the next start.
  run ac_13_15_5_release_starts_run = init
    .then(voiceStart)
    .then(localDone(2))
    .then(release)
    .then(autoStart)
    .expect(all { runState == Local, changes == 0 })
    .then(localDone(2))
    .then(autoStart.fail())
}
