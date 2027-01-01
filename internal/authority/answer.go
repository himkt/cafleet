package authority

import (
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"slices"
	"time"

	"github.com/himkt/cafleet/internal/backend"
	"github.com/ncruces/go-sqlite3"
)

type Owner struct {
	RunID, Epoch, PID                                         int64
	Kind, StartIdentity, Nonce, Backend, DatabaseIdentityJSON string
}

type Episode struct {
	MemberID, FleetID, DirectorID, InteractionID, EpisodeSeq, EventID, MessageID int64
	OpeningRule                                                                  string
}

type AnswerKey struct{ Decision, Choice string }

type Stage struct {
	Bytes []byte
	Focus string
}

type Plan struct {
	ID, Backend, Rule, Choice string
	Key                       AnswerKey
	Persistent                bool
	Stages                    []Stage
}

type Request struct {
	Kind, Rule, Semantic, Correlation, Focus string
	Choices                                  []string
	Plans                                    []Plan
}

type Observation struct {
	Episode                                                    Episode
	Request                                                    *Request
	Blocker                                                    string
	Generation, Human, Pointer, Gap, Instance, Turn, OutputSeq uint64
}

type Drain struct {
	Instance, Turn, Human, Pointer, OutputSeq uint64
	Complete, Quiescent, Healthy              bool
}

type Inspection struct {
	Token, Reason string
	Keys          []AnswerKey
}

type Response struct {
	Owner                              Owner
	DirectorID, InteractionID, EventID int64
	Token                              string
	Key                                AnswerKey
}

type Status uint8

const (
	Pending Status = iota
	Held
	Rejected
	Accepted
	Uncertain
)

type Progress uint8

const (
	ZeroBytes Progress = iota
	Partial
	Submitted
	Unknown
)

type Reply struct {
	Status   Status
	Progress Progress
	Reason   string
}

type WriteKind uint8

const (
	WriteCount WriteKind = iota
	WriteRetryZero
	WriteFailedZero
	WriteUnknown
)

type WriteResult struct {
	Kind  WriteKind
	Count int
	Err   error
}

type Controller struct {
	conn      *sqlite3.Conn
	owner     Owner
	clock     func() time.Time
	entropy   io.Reader
	current   *inspectionBinding
	pending   *pendingAnswer
	lastDrain Drain
	answered  map[int64]Episode
}

type inspectionBinding struct {
	live  Observation
	token string
	plans []Plan
}

type pendingAnswer struct {
	live        Observation
	plan        Plan
	deadline    time.Time
	nextStage   int
	stageOutput uint64
}

var errDeadline = errors.New("permission answer deadline expired")

func NewController(conn *sqlite3.Conn, owner Owner, clock func() time.Time, entropy io.Reader) *Controller {
	return &Controller{conn: conn, owner: owner, clock: clock, entropy: entropy, answered: make(map[int64]Episode)}
}

func (c *Controller) Inspect(live Observation, drain Drain, deadline time.Time) (_ Inspection, err error) {
	c.invalidateChangedBinding(live)
	defer func() {
		if err != nil {
			c.current = nil
		}
	}()
	if err := c.validateDurable(live, deadline); err != nil {
		return Inspection{}, err
	}
	fresh := c.takeDrain(live, drain)
	if reason := live.Blocker; reason != "" {
		return Inspection{Reason: reason}, nil
	}
	if _, answered := c.answered[live.Episode.InteractionID]; answered {
		return Inspection{Reason: "an answer was already sent for this episode"}, nil
	}
	if !fresh || live.Request == nil || !backend.Agent(c.owner.Backend).PermissionOpeningMatchesLive(live.Episode.OpeningRule, live.Request.Rule) {
		return Inspection{Reason: "current executable permission request unavailable"}, nil
	}
	if c.current == nil {
		live.Request = cloneRequest(live.Request)
		plans, err := testedPlans(live.Request, c.owner.Backend)
		if err != nil {
			return Inspection{}, err
		}
		if len(plans) == 0 {
			reason := "current executable permission request unavailable"
			if live.Request.Kind == "question" {
				reason = "question has no tested answer"
			}
			return Inspection{Reason: reason}, nil
		}
		var entropy [32]byte
		if _, err := io.ReadFull(c.entropy, entropy[:]); err != nil {
			return Inspection{}, fmt.Errorf("read permission token entropy: %w", err)
		}
		c.current = &inspectionBinding{live: live, token: hex.EncodeToString(entropy[:]), plans: plans}
	}
	if err := c.checkDeadline(deadline); err != nil {
		return Inspection{}, err
	}
	view := Inspection{Token: c.current.token, Keys: make([]AnswerKey, 0, len(c.current.plans))}
	for _, plan := range c.current.plans {
		view.Keys = append(view.Keys, plan.Key)
	}
	return view, nil
}

func (c *Controller) Respond(response Response, live Observation, deadline time.Time) (Reply, error) {
	c.invalidateChangedBinding(live)
	if err := c.checkDeadline(deadline); err != nil {
		return Reply{}, err
	}
	if !sameOwner(response.Owner, c.owner) {
		return Reply{}, errors.New("permission response owner identity changed")
	}
	if !validToken(response.Token) {
		return Reply{}, errors.New("a lowercase 64-hex request token is required")
	}
	if !response.Key.valid() {
		return Reply{}, errors.New("permission response requires allow, deny, or a choice ID")
	}
	if answered, found := c.answered[response.InteractionID]; found {
		if !response.matchesEpisode(answered) {
			return Reply{}, errors.New("permission response episode identity changed")
		}
		return Reply{Status: Rejected, Reason: "an answer was already sent for this episode"}, nil
	}
	if live.Blocker != "" {
		return Reply{}, fmt.Errorf("permission request is blocked: %s", live.Blocker)
	}
	if c.current == nil || c.current.token != response.Token || !response.matchesEpisode(live.Episode) {
		return Reply{}, errors.New("permission response token identity changed")
	}
	if err := c.validateDurable(live, deadline); err != nil {
		c.current = nil
		return Reply{}, err
	}
	if reason := response.Key.kindMismatch(live.Request.Kind); reason != "" {
		return Reply{Status: Rejected, Reason: reason}, nil
	}
	index := slices.IndexFunc(c.current.plans, func(plan Plan) bool { return plan.Key == response.Key })
	if index == -1 {
		if response.Key.Choice != "" {
			return Reply{Status: Rejected, Reason: fmt.Sprintf("choice %s has no tested answer for this question", response.Key.Choice)}, nil
		}
		return Reply{}, errors.New("selected permission decision is unsupported")
	}
	if c.pending != nil {
		return Reply{Status: Held, Reason: "another programmatic input is pending"}, nil
	}
	live.Request = c.current.live.Request
	c.pending = &pendingAnswer{live: live, plan: c.current.plans[index], deadline: deadline}
	return Reply{}, nil
}

func (c *Controller) Advance(live Observation, drain Drain, write func([]byte) WriteResult) (Reply, error) {
	c.invalidateChangedBinding(live)
	answer := c.pending
	if answer == nil {
		return Reply{}, nil
	}
	if err := c.checkDeadline(answer.deadline); err != nil {
		return c.stop(err, "deadline_expired")
	}
	fresh := c.takeDrain(live, drain)
	ready, err := answer.stageReady(live)
	if err != nil {
		reason := "write_failed"
		if live.Human != answer.live.Human || live.Pointer != answer.live.Pointer {
			reason = "manual_input"
		}
		return c.stop(err, reason)
	}
	if !ready || !fresh {
		return Reply{}, nil
	}
	if write == nil {
		return c.stop(errors.New("permission answer writer is absent"), "write_failed")
	}
	stage := answer.plan.Stages[answer.nextStage]
	attempted := false
	reply, err, busy := c.writeStage(live, answer.deadline, func() (Reply, error) {
		attempted = true
		result := write(slices.Clone(stage.Bytes))
		return c.recordWrite(result, len(stage.Bytes), live.OutputSeq)
	})
	if busy {
		return Reply{}, nil
	}
	if err != nil && c.pending != nil {
		if !attempted {
			c.current = nil
		}
		reason := "write_failed"
		if errors.Is(err, errDeadline) {
			reason = "deadline_expired"
		}
		return c.stop(err, reason)
	}
	return reply, err
}

func (c *Controller) recordWrite(result WriteResult, size int, output uint64) (Reply, error) {
	answer := c.pending
	switch result.Kind {
	case WriteRetryZero:
		if result.Count == 0 {
			return Reply{}, nil
		}
	case WriteFailedZero:
		if result.Count == 0 {
			err := result.Err
			if err == nil {
				err = errors.New("permission answer write failed")
			}
			return c.stop(err, "write_failed")
		}
	case WriteCount:
		if result.Count > 0 && result.Count <= size {
			c.answered[answer.live.Episode.InteractionID] = answer.live.Episode
			if result.Count < size {
				c.pending = nil
				return Reply{Status: Uncertain, Progress: Partial, Reason: "short_write"}, nil
			}
			answer.nextStage++
			answer.stageOutput = output
			if answer.nextStage == len(answer.plan.Stages) {
				c.pending = nil
				return Reply{Status: Accepted, Progress: Submitted}, nil
			}
			return Reply{}, nil
		}
		if result.Count == 0 {
			return c.stop(errors.Join(errors.New("permission answer wrote zero bytes"), result.Err), "write_failed")
		}
	case WriteUnknown:
		c.answered[answer.live.Episode.InteractionID] = answer.live.Episode
		c.pending = nil
		return Reply{Status: Uncertain, Progress: Unknown, Reason: "write_failed"}, nil
	}
	c.answered[answer.live.Episode.InteractionID] = answer.live.Episode
	c.pending = nil
	return Reply{Status: Uncertain, Progress: Unknown, Reason: "write_failed"},
		fmt.Errorf("invalid permission write outcome: kind %d, count %d for %d bytes", result.Kind, result.Count, size)
}

func (c *Controller) stop(err error, reason string) (Reply, error) {
	answer := c.pending
	c.pending = nil
	if answer.nextStage > 0 {
		return Reply{Status: Uncertain, Progress: Partial, Reason: reason}, nil
	}
	return Reply{}, err
}

func (c *Controller) invalidateChangedBinding(live Observation) {
	if c.current != nil && !sameObservation(c.current.live, live) {
		c.current = nil
	}
}

func (c *Controller) checkDeadline(deadline time.Time) error {
	if !c.clock().Before(deadline) {
		return errDeadline
	}
	return nil
}

func validToken(token string) bool {
	if len(token) != 64 {
		return false
	}
	for i := range len(token) {
		b := token[i]
		if !(b >= '0' && b <= '9' || b >= 'a' && b <= 'f') {
			return false
		}
	}
	return true
}

func (r Response) matchesEpisode(episode Episode) bool {
	return r.DirectorID == episode.DirectorID && r.InteractionID == episode.InteractionID && r.EventID == episode.EventID
}

func (c *Controller) takeDrain(live Observation, drain Drain) bool {
	if !drain.Complete || !drain.Quiescent || !drain.Healthy ||
		live.Instance != drain.Instance || live.Turn != drain.Turn || live.OutputSeq != drain.OutputSeq ||
		live.Human != drain.Human || live.Pointer != drain.Pointer {
		return false
	}
	if c.lastDrain.Complete && c.lastDrain.Instance == drain.Instance && c.lastDrain.Turn >= drain.Turn {
		return false
	}
	c.lastDrain = drain
	return true
}
