# Inside ADK-Rust v3

## 00:00 · What can you build with ADK-Rust?

**Ada** I closed the terminal while your agent was asking permission. Did I just kill the job?

**James** Let’s find out. I’ve given it one tiny job. Append the word once to a file. If it runs twice, we’ll see two lines.

**Ada** Welcome to ADK-Rust, the podcast on autonomous AI agents.

**Ada** ADK-Rust is a framework for building AI agents in Rust. In version three, you can give an agent a job that wakes on a schedule, survives a disconnect, and asks before it acts.

**James** Let’s build one. I’ve got Studio open in VS Code, two shipping tests, and a checkout that can’t tell me what delivery costs.

**Ada** If you’re new to agents, here’s the short version. The model chooses a next step. Your application decides which tools are available, runs an allowed tool, and gives the result back to the model.

**Ada** ADK-Rust puts each of those jobs in a Rust package, called a crate. Start with adk-agent for the agent, adk-model for the model connection, adk-tool for actions, and adk-runner to run the conversation.

**James** So if my customer asks again tomorrow, the session can hold the conversation, memory can hold a preference, and an artifact can hold the workbook I made. Those are separate crates because a message, a fact, and a file need different storage.

**James** For teams, adk-graph connects the steps. For autonomy, adk-harness does the project work and adk-kernel keeps the job alive. The person meets the agent through a surface, a voice connection, or both.

**Ada** There’s also adk-vision for images and adk-realtime for live conversations like Mia’s. For a product team, adk-auth, guardrails, evaluation and telemetry help answer four questions. Who acted? Was the action allowed? Did the agent do the right thing? And what happened along the way?

**Ada** If you’ve used LangGraph, you’ll recognize shared state and a graph you can resume. Microsoft Agent Framework also offers agents, a harness and workflows. These are sensible comparisons when you’re choosing a framework.

**Ada** The reason to look closely here is the Rust application you get to ship. A voice agent can call the same governed tool as a text agent. A worker can continue a job after its first client disconnects. We’re going to exercise those boundaries.

**James** And I’m James. Say you want an agent to prepare a status report every weekday. You’d like it to read the team’s notes, check each claim against those notes, and have a draft ready by nine. Publishing that report under your name is a separate decision. How much of that can we actually put in a Rust application?

**Ada** All of those pieces are in the starter project we’ll open today. There’s a schedule, a way to check the draft, a budget for the run, and a publishing tool that waits for approval. Later we’ll run a second agent against a broken checkout. You’ll see the exact edit it asked to make and what the customer actually sees after we approve it.

**James** And if you come to this from application development, there’s a reason to stick around after the code works. An agent might do the right thing, then lose its connection before it tells you what happened. What do you tell the customer? Version three gives the application a record it can check. We’ll hit that exact situation in one of our runs.

## 03:22 · The journey from v1 to v3

**James** In version one, the unit you built was an agent inside your application. You chose a model, gave it instructions, and made a set of tools available to it. Imagine that one tool takes an order number and returns the shipping status. The model decides to look up the order. Your function talks to the order system. The customer gets an answer based on what the function returned.

**Ada** Where does the agent get the order number if my next question is just “When did it ship?”

**James** The conversation and the earlier tool result are in a session. That was part of the foundation. So were multiple model providers, teams, graph workflows and live voice. You could build an assistant that carried a conversation, used company tools and handed a question to another agent. You could choose the parts your Rust application needed.

**Ada** By version two, you could give a coding agent a goal, tell it how to check the result and save its place between attempts. Workflows could pause for a decision. Agents could already respond to events. The Playground has an example that makes the idea of saved progress easy to see. One step adds one to five. The next doubles it. You can run both, or save after the addition and resume at the doubling step.

**James** Both runs should give twelve. If we get fourteen after resuming, we’ve done one step twice. That sounds like a minor arithmetic bug until the repeated step is sending an email or creating a booking. We’ll run that exact example later.

**Ada** What changes with v3 is who owns the work. The kernel can keep a job while the terminal that asked for it goes away. It can wake it on an event, wait for somebody to decide, and let another interface reconnect to that job. The harness is the agent that works in the project. The kernel is the service that keeps track of the job. That distinction will matter throughout the episode.

## 05:16 · Install ADK-Rust 3.0 from crates.io

**Ada** Here’s the ADK-Rust 3 website. Open Framework for the architecture, Studio to design a team, and Playground to find a small example you can run.

**Ada** To add version three to an existing Rust application, run cargo add adk-rust at three point zero point zero. Cargo writes the dependency to your manifest. The default tier gives you the agent, model, runner, and sessions.

**James** For a new application, install cargo-adk version three point zero point zero from crates dot io. That gives you the cargo adk command. The separate adk-cli package installs the adk-rust runtime command. There are two names because one creates projects and the other runs them.

**James** List the templates and choose the job you want to build. The harness starter gives you an agent you can use in your working directory. The autonomous starter adds the example weekday report. We’ll open both.

**Ada** Here’s the first command I’d actually run. Cargo ADK, new, ops-agent, template autonomous. We specified a provider and a model so you can see exactly what goes into the project. Open the directory it creates. Start with the notes folder, the rubric, and the publish tool. You can understand the job from those three files before you’ve read a line of the scheduling code.

**James** The first check can run without sending anything to a model. The project includes a test around publishing. Then, when you want generated reports, configure the provider locally. You can inspect how the template is wired before you decide which model should do the writing.

## 06:56 · Agent architecture · instructions, tools and team design

**Ada** Before we give the checkout a model, I want to know which part owns the price. A customer can ask for express in a dozen ways. The model can interpret all of those. There should still be one rate table.

**Ada** Here it is in shipping dot J S. In this project the tool boundary is a function the application can test. The page knows how to display dollars. The function returns cents. The agent is allowed to ask what the function does. Permission to change it is a separate decision.

**Ada** Before we build a team, let’s give one person responsibility for the answer. In this file, checkout owns the conversation with the shopper. Delivery has one job: answer a shipping question. The word delegate means the specialist returns its result to checkout. With a handoff, the specialist would take over the conversation. That choice changes who answers the customer.

**James** For this order, one specialist is enough. If a refund also needs a stock check, those two checks can run in parallel. A final step waits for both answers before it responds. That’s the fan-out, fan-in pattern in this file. A review loop makes sense for a different job, like revising a draft. Give the loop a stopping condition and a limit on how many times it can run.

**James** Let’s follow one request all the way through. A customer wants the shipping charge for express delivery. Our application owns the rate table. The model has instructions and a tool it can ask to call. The runner takes the request, opens the session and gives the agent a turn. The model can return a proposed tool name and the arguments it wants to send.

**Ada** That word “proposed” is important. At this point nobody has looked up a price. The framework checks whether the call may run. If it can, the tool reads the rate and returns a value. The model can then put that result into a sentence. You can inspect each step independently. If the customer sees the wrong price, check which delivery method went into the tool and which value came back.

**James** It also helps to separate a few things an application can remember. The session has the conversation about this order. A file such as a generated workbook is an artifact. A saved fact that applies next week belongs in memory. A company’s shipping policy can live in documents the agent searches. The same customer question might need two of those. They have different lifetimes and different owners.

**Ada** Here’s a design choice I’d make before writing the first prompt. The shipping service gets to decide the rate. The model gets to interpret the customer’s question. If the rate table has no entry for their address, the tool should say so. That gives the agent something truthful to explain, and it gives the developer a result they can test.

**James** You can use models from several providers or one running locally. V3 adds an ordered fallback across providers. You decide which failures can move a request to the next model. For a service answering public product questions, that can keep an answer moving during an outage. For a private document, make sure every model in that list is one you intend to receive that document.

**Ada** Switching models is also a good way to find a weak test. If your test expects the agent to say “five dollars” in exactly your preferred sentence, a harmless wording change can fail it. If the test expects the express rate to come from the rate tool, and the amount to match the order, you’re testing what your customer depends on.

**James** That gives us a design we can reason about. If the words are wrong, inspect the model turn. If the price is wrong, inspect the function. If the right change happened twice, inspect the tool history and the system that received the change.

**James** We can demonstrate the failure without a model at all. Standard and express call the same function. In the checkout both depend on the same missing value. A failing test gives the agent a target it can verify.

## 10:59 · The harness, goals, and what counts as done

**Ada** Let’s try the shortest path to a harness. Run cargo adk new report-harness with the harness template, then open that folder. You get project instructions, a configuration file, a Rust entry point, and a test.

**Ada** The first decision is what the agent may change. In plan mode it should be able to inspect a project and propose a change. We want the application to refuse the write even when the model asks for it.

**James** Let’s run the test in plan mode. The harness refuses to write the file. The test passes.

**James** When you’re ready to talk to a model, configure the provider in the project and run cargo run. The same project can serve a local interface, or you can give it a goal with a command that verifies completion.

**Ada** Open the autonomous template again. The harness can read project instructions and files, use project tools, work with other agents and check its results. A developer can put the harness in a terminal, serve it to another application, or embed it. Our status-report project gives it a narrow assignment. Look at the notes, draft the report, and meet the criteria in the rubric.

**James** What makes a good criterion for that report? “Write a good summary” leaves the person reading it to do all the checking. “Include every blocker named in the notes, give its owner if the notes name one, and don’t invent a date” tells a reviewer what to look for. Those are example criteria you could write for your own team. Open the supplied rubric to see how this project phrases its checks.

**Ada** For code you can often do better than a written rubric. Give the harness a command whose exit status means something. Our checkout goal says to fix two shipping tests. The success condition runs the original tests. The agent can try an edit and reconsider it if the check fails. In our separate goal run it met that condition on the first iteration.

**James** Who checks an agent’s own written work? In the status example, a grader sees the result and grades it against the rubric in a separate context. Failed criteria feed back into another attempt. That separation helps when you want a second reading of a draft. Where there’s a hard fact like a price, a calculation or a passing test, I’d give the agent that independent check as well.

**Ada** And I’d decide when to stop trying. This template has a per-run limit on model calls and cost, plus a daily spending limit on background work. Those are example settings in this project. A quick helpdesk lookup and a long review of a repository deserve different budgets. Decide what to do when the limit is reached. For a report, keeping the draft for a person to finish may be a perfectly useful outcome.

## 13:44 · The kernel, wake-ups and recovery

**James** Suppose the harness is ready and it’s Sunday night. What’s running? The kernel can run as a service. It has a list of jobs and what each is waiting for. The status-report template has a weekday schedule. While it’s waiting for Monday, it doesn't have to send a question to the model every few minutes asking whether it’s time.

**Ada** A clock is only one way to start. A file change can wake a job when a build result arrives. A signed webhook lets another service deliver an event. A queue can supply a message. Another job finishing can wake work that depends on it. An approval can wake the job that asked the question. Pick the event that actually means the work is ready.

**James** And if the machine is off at nine? The answer depends on how the schedule handles a missed run. We ran the project’s example with a clock the test can advance. The host stopped, the clock moved forward, and the next boot handled the missed firing once. You can see the checks for the file and the signed audit record. That’s a reproducible test of the policy without waiting overnight.

**Ada** Now consider a different interruption. A worker has claimed a job and dies halfway through. A durable store records the job’s state. The worker’s claim expires, so another worker can pick it up from a checkpoint. To do that across a restart you need storage that survives the restart. The starter project opens a SQLite file. Using memory alone during development gives you a different lifetime.

**James** Recovering the position is half the problem. What if the last thing the agent did had a side effect? An action ledger records tool work so the runtime can account for an action when a run resumes. External systems still have their own behavior. If your payment provider accepts an idempotency key, use it. Your system and the provider can then refer to the same purchase attempt if a network response gets lost.

**Ada** When you’re operating the agent, start with three questions. What woke it? What is it waiting for now? What action has already happened? The process table, the pending decisions and the tool history answer different parts. A transcript that just ends with “working on it” won’t tell you enough on its own.

## 16:02 · Governed tools and security by default

**Ada** Let’s look closely at an approval. Here’s a real one from our checkout recording. The agent is asking to edit a file named shipping dot J S. The request shows the original text and the replacement. You have enough information to make a meaningful decision. If the only question you saw was “Do you trust this agent?”, you’d still need to ask what it intends to do.

**James** In v3 the model-driven agent, the coding runtime, the harness and realtime agents use a shared authorization path for tools. The action can be allowed, denied, or held for a decision. An approval is tied to the acting agent, the tool’s origin, the tool name and the arguments. A change to the destination email address is a change to the action you’re approving.

**Ada** Permissions can apply at different levels. In a purchase workflow the user may have a role that allows requests under a certain amount. A merchant may still be outside the company’s approved list. And a real payment provider may need a separate approval of its own. A human saying yes to one question doesn’t automatically satisfy every other rule in that chain.

**James** The defaults change the first five minutes of setting up a server too. The v3 launchers bind to the local machine. Serving other machines or accepting requests from another browser origin takes explicit configuration. Tools with declared argument schemas check the arguments they receive. Those details matter when a prototype leaves your laptop and somebody else starts depending on it.

**Ada** What if you need to stop a running system while you investigate? Workers sharing the governance store can observe a freeze that stops new model and tool calls. A signed audit log gives you a record of calls and decisions you can verify later. An action that has already reached another system may need its own correction. That’s why it’s worth deciding which calls deserve review before deployment.

**James** Here’s the practical test I’d do with any new tool. Run a harmless request it should allow. Run one it should refuse. Then change one argument in an action you previously approved. Check the actual destination and the audit trail. A product that can only demonstrate the happy path leaves you guessing about the moment a user needs the controls most.

## 18:25 · Studio, the agent web home and the Developer panel

**Ada** I can see the team on the canvas. Which part decides who gets the question?

**James** The coordinator. Open its routes, then watch the graph run. We can tell which specialist answered.

**Ada** Here’s our checkout team in Studio. Follow the line to its specialist. Open the greeting test and compare the reply we expect. I’ll run it here, then open the terminal. It’s the same project. Both runs pass.

**James** The canvas helps me design the team. To investigate why one customer got the wrong response, I want the record of a particular run. That is where the workflow observer comes in.

**Ada** If someone gave you a running agent, this is where you could use it. We’re in the ADK-Rust web home. In Threads, the list on the left tells me who I can talk to. I’ll select the invoice agent. The middle is our conversation. On the right I can see whether anything needs my decision.

**James** Let’s give it a job. I’ll type “Bill Acme for October” and press Send. This workshop uses a scripted invoice for forty-two dollars and a local test payment service. Watch the thread. The agent has prepared the invoice. Now it’s waiting for a person to authorize the charge.

**Ada** Open Decisions. Here’s the customer, the amount, and the action we’re being asked to approve. Before I decide, I want to know how the agent got here. I’ll open the developer panel for this thread. The session is the record of this particular conversation.

**James** This is what observability means here. We can inspect what actually ran. The tree lists steps. The graph names the agents or steps involved. The trace puts activity on one clock. When I select a step, the inspector shows its details. That helps me tell time spent running from time spent waiting for approval.

**Ada** Now open Runs. Follow the invoice from left to right. Draft is done. Pay is waiting for me. Receipt hasn’t run yet. I’ll check the amount again, then approve this one charge. Watch pay finish and receipt run. Both changes belong to the same invoice.

**James** I can still open the payment step after it finishes. Here’s what changed, and here’s the approval behind it. Back in the thread the decision is cleared. When a customer asks whether we charged them, we have a record to inspect before we try anything again.

**Ada** In v2, ADK UI showed why you might want an agent to draw a form or a table. In v3, you enable generated interfaces through ADK-Surface. Studio designs the agent. A surface is where the end user meets it. Here’s the form that person actually sees.

**James** Picture a customer choosing a delivery method. The agent can draw a little form in the conversation. The customer picks express and submits. Now suppose the next operation is charging the customer. The submitted form gives the application the customer’s selection. The runtime checks the payment action and can present its own trusted approval. The agent drawing the form doesn’t grant itself permission to charge anyone.

**Ada** A surface is also how different people reach the same job. The person at a terminal and the person in a browser can see the same pending decision. A paired phone or a connected chat channel can bring work back to somebody who stepped away. In the release notes, the harness, kernel and surfaces are marked beta. The workflow observer is a feature a host mounts. Check the features your application enables before looking for a particular tab.

## 22:07 · Mia in realtime, local vision and agent protocols

**James** What changes if the customer speaks instead of typing?

**Ada** Let’s ask Mia. Listen to her answer, then look at the tool she called to get it.

[Mia’s realtime voice demo] [Connecting to Gemini Live]

**Caller** Mia, search the documentation for graph workflows. In one sentence, what does a graph let my agents do?

[Mia calls search_adk_docs]

**Mia** Graphs let you build complex, stateful workflows using loops and multi-step reasoning, where different agents or tasks pass information between themselves. Are you looking to create a simple loop or something more intricate?

[Review the tools and live-session panels.]

**Ada** If you build a voice assistant for a shop, keep the product lookup and the action that charges a card as distinct tools. A fast voice interface still needs a clear place for that second decision.

**James** If the user is on a warehouse floor with both hands occupied, the first interface you design might be voice. ADK-Rust supported realtime conversation before v3. A voice agent can listen through a supported provider, use a lookup tool and speak the answer. You choose who can hear private details and which actions are appropriate for a spoken decision.

**Ada** V3 brings the tool authorization rules into those realtime calls. In our kernel test the voice surface can answer a parked request that the policy permits, and the test checks that the action happens once. A person saying “yes” needs context. Which request are they answering? Which session does it belong to? For a consequential change, you can give the person a screen showing the exact action.

**Ada** Vision adds another kind of input. An image-capable model could already receive a picture. The experimental ADK-Vision toolkit gives a developer more control over how the application reads that picture. It can work with regions in the original image, use a local reader, and show the crop that a cloud model would receive if a request needs to leave the device.

**James** Take a supplier invoice. The reviewer wants to check one line total. It helps to see the number and the part of the page it came from. A local reading step can keep the document on the machine. If cloud interpretation is allowed for a difficult region, a reviewer can inspect that region before approving it. In the checkout film we take the local route. The model has only the screenshot, and we can check its answer against the page.

**Ada** Here’s the checkout screenshot. The local vision model reads the shipping charge and the order total. Now we crop the price rows from that same image.

**Ada** For an invoice reviewer, that is the difference between asking someone to trust an extracted number and giving them the few pixels they can inspect. The workshop includes the original image and the Rust program that produces this crop.

**Ada** Video adds a time dimension. With a configured watch condition, an object entering a region in a camera feed can wake a job. A video analyst can index a clip so a later answer can point back to a time range. Those are different products. One needs to recognize an event as it happens. The other needs to help someone find evidence afterward. Decide which one your user is asking for before choosing the model and storage.

**James** Three initials come up a lot in integrations. MCP connects an application to tools and data. A2A connects agents running as separate services. ACP, the Agent Client Protocol in this discussion, connects an editor or client to a coding agent. These connections existed before v3. The new release can also serve an ADK agent as an MCP tool, supports A2A version negotiation, and updates the ACP integration.

**Ada** For example, one team might already operate an Excel tool server. A second team can use MCP to reach those tools without implementing spreadsheet editing again. If that second team offers a whole research agent with its own deployment and state, another service can delegate work over A2A. And if the person asking for the work lives in a code editor, ACP gives that editor a way to talk to the agent. Each protocol solves a particular connection.

## 26:31 · The ADK-Rust website and websites that agents can operate

**Ada** We’ve used the ADK-Rust website to explore the framework. In v3, you can also build your own site with a public page for people and an agent-facing interface for software.

**Ada** The Agentic Web Protocol, or AWP, lets software discover what your site offers and which actions it can request.

**James** Imagine a bakery that wants visitors to see its opening hours and ask about a cake. A person visits the page. An agent working for a customer needs to discover which actions the site offers and how to submit an inquiry. AWP two gives the site a signed contract and signed releases. Another application can verify who signed what it’s relying on.

**Ada** The experimental website product takes that further. The owner sets the charter, which says what the agents are responsible for and what they’re allowed to do. Think of the difference between drafting a change to opening hours and publishing it, or between preparing an email and sending it. The owner can give those actions different rules and a budget. The v3 guide walks through a local site, its agent-facing service and its owner’s web interface.

**James** When I’m showing that to a business owner, I’d start on the public page and ask what a customer can actually do. Then switch to the owner’s view and show who controls that action. Finally look at the release and the signed contract. In the demo chapter you’ll see the verifier accept a correctly signed site and reject a signature from the wrong signer. The check gives the word “signed” a consequence you can observe.

## 28:06 · Live field test · the broken checkout

**James** Forty dollars of goods, but the delivery price is missing. Watch the two shipping tests fail. Here’s the missing price in the code. Rerun the tests, then reload the checkout. Choose express. The total changes.

**Ada** We’re ready to put the pieces together. The next segment is our recorded checkout investigation. Keep an eye on three things. Which file did the agent read? What exactly did we approve? And did the original tests pass after the edit? There’s a local-model take and a second take with Gemini. Each starts from a fresh copy of the same broken shop.

**Ada** I closed the terminal while your agent was asking permission. Did I just kill the job?

**James** Let's find out. I've given it one tiny job. Append the word once to a file. If it runs twice, we'll see two lines.

**Ada** Here’s the run behind that opening. The terminal asked to write a line. We closed the connection. Look at the next two checks. Another client saw the pending request, and the job finished with the terminal disconnected. One write.

**James** That example uses a scripted model to test the kernel. Let’s give a real model a problem it has to find for itself. This is a working checkout, and the agent is running on my machine.

**Ada** I’ve got forty dollars of notebooks. Standard delivery is selected. Look at shipping. It’s empty. I’ll switch to express. Still empty, and the page can’t give me a total.

**James** Here’s the same failure from the code. I’m running the two shipping tests. Standard expects five hundred cents. The function returned no value. Express fails too. We’ll keep these exact tests and come back to them after the edit.

**Ada** ADK-Rust is a framework for building AI agents in Rust. An agent uses a model to choose its next step and tools to do the work. File reading and tool calls go back to version one. Watch what our agent can learn by reading one file.

**James** In version two we could give a coding agent a goal and a check. Here’s that workflow on another copy of the shop. The check is the test command. I’ve allowed two attempts. The agent edits the function, then the verifier runs the tests. We can inspect the result.

**Ada** For the version three run, I’m using the kernel. On screen is a separate take with Gemini. I’ve told the kernel to watch a build result file. When our tests fail, the demo writes that result. The command that set up the watch can exit. We can follow the agent in the web interface.

**James** Now we’re in the local take, with Qwen running through Ollama. It gets a request to investigate shipping and a tool that can read the project. There’s its read of shipping dot J S. The rates in that file are stored in cents. The checkout is asking for a field called price.

**Ada** Here’s the decision I have to make. The agent wants to change price to cents in the shipping file. The tests stay as they are. I can inspect the original and replacement text before anything changes.

**James** I’ll choose Allow once. Watch the pending request leave the inbox. Now let’s check the file itself.

**Ada** One line changed. Both delivery methods use that same line. If our diagnosis was right, this one edit should fix both prices.

**James** I’m refreshing the checkout. Standard delivery shows five dollars, and the total is forty-five. I’ll switch to express. Twelve dollars shipping. Fifty-two total. Back to standard, and we’re at forty-five again.

**Ada** And here are the two tests we started with, run again in the edited workspace. Two passed. Nobody changed the expected values.

**James** There’s one more result I’d show anyone operating an agent. On our first take, the kernel marked the job failed. The edit had already run, but the model ended its turn without a closing answer. The tool history shows the replacement. The tests and the checkout tell us whether it worked.

**Ada** Let’s ask a second agent to review the rates. Team workflows were already possible before v3. Here the harness calls its explore team member with a specific question about shipping. You can read that request in the session.

**James** The distinction matters in this project. The read-only reviewer found five hundred cents for standard delivery and twelve hundred for express. You can compare that answer with the prices we actually saw. What if all the reviewer has is the page a customer sees? I’ve captured the express checkout as an image. The next program gets those pixels. It gets no access to the shipping function or the browser’s page data.

**Ada** This is the experimental ADK-Vision library running a local vision model. I’m asking two things. What is the shipping charge? What is the order total? Its answer is twelve dollars and fifty-two dollars. Compare that with the screenshot. Both match.

**James** Voice conversations go back to v1. Here’s a repeatable v3 voice test with a scripted voice provider. A job is waiting on a write. The voice surface receives a yes, the kernel wakes the job, and the test checks that the note was written once.

**Ada** Here’s an external tool, reached through M C P. This example starts a real tool server. The first read runs. When the server changes the tools it offers, the next call waits for another approval. That’s v3 governance applied to a connection we already had.

**James** Two other connections have their own checks. A C P lets an editor talk to an agent. This client and server agree on a protocol version. With A two A, a client reads a running agent’s description. And for websites, A W P version two can verify a signed site. The checks include a signature from the wrong signer.

## 34:00 · Graph recovery and advanced team orchestration

**James** Let’s change seats. Here are three Playground programs you can run yourself. We’ve kept these earlier examples in the episode because they show capabilities developers already had before v3. The workshop adds new v3 runs for graph teams, semantic memory, vision, and the harness.

**James** You can compare the graph that resumes one arithmetic step with the team graph we just ran. Both preserve progress. Only one needs a conversation between specialists.

**Ada** First, graph recovery. A graph gives names to the steps in a workflow and says which step follows which. This one has two operations. Add one. Double the result. Look at the checkpoint the example prepares for the resumed run. The state is already six, the step is one, and the pending node is double. What should the runner do when it sees those three things?

**James** Run the checkpoint example. It resumes at double. The result is twelve.

**Ada** If you’re learning this, try changing the starting input on a scratch copy. Predict the fresh result before running it. Then change the saved value in the resumed case. Which result should change? That little experiment teaches you what a checkpoint actually contains. In a larger workflow, inspecting the same state can explain why a second worker used the right input after a handoff.

**James** The version history is especially clear here. This Playground example uses an in-memory checkpointer and an explicitly prepared checkpoint. V2 already had graph resume. V3 adds durable jobs and workers around work of this kind. The checkout recording showed a separate client acting on a job owned by the kernel. That exercises a different layer from resuming a single graph node.

**James** How do we keep a team of agents from talking in circles? Start with an outcome and the state they share. In this graph a researcher produces a finding and a writer turns it into an answer. Each step has a name, so we can see who produced each event.

**Ada** The graph stops the first time it checks the order. Resume it, and shipping finishes once.

**James** Watch the authors as the team runs. The researcher finishes first. The writer follows, and the check passes.

**Ada** The model can change its wording on the next run. The property we care about is who contributed and whether the writer received the finding in the right order. That is the contract you can test as the team grows.

**Ada** A larger team, sometimes called a swarm, needs more design. For a shop with several warehouses, you might send one independent availability check to each location. Join those results before promising delivery. Put a limit on the number of workers and give one step responsibility for the customer-facing answer.

**James** Let’s run the team we designed earlier. The model replies in this example are scripted so you can repeat the test. The team runtime does the delegation. Read the authors in order. Delivery returns twelve dollars. Checkout answers the shopper with a total of fifty-two. The receipt records one relationship, and the team finishes.

**Ada** Supervisor teams and parallel workflows were already available in version two. Version three adds a team design for agents that work with images. Say a customer sends this checkout screenshot because the total looks wrong. One member finds the price on the screen, another interprets it, and a third checks that interpretation against the pixels.

**James** I’ll validate that design. Read the three capabilities in the terminal. The perceiver reads the full image locally. The reasoner works with the information released to it. The verifier checks the pixels. If the reasoner and verifier disagree, the vision team can put both opinions and the image in front of a person. This command checks the team’s roles and routes. The local vision example earlier ran the image model.

**Ada** What if a worker fails? In our second graph, validation fails while shipping is queued. Look at the first count. Shipping ran zero times. On the next turn the graph resumes, ships once, and the audit step still has a total of one execution across both turns.

## 38:24 · Scoped memory, semantic facts and vector search

**Ada** The second example is for anyone building an assistant for more than one project. The program stores global facts as well as entries for project alpha and project beta, under the same demonstration user. Imagine I work on two products with different deployment instructions. If I ask for the release process while I’m in alpha, an answer from beta could be perfectly fluent and completely wrong.

**James** Search from each project in turn. Deleting one project’s entry leaves the other one intact.

**Ada** I like the deletion check even more. The example deletes matching information inside alpha, then searches again. Global results and beta’s results are checked against their earlier counts. That’s how you find a bug where forgetting one piece of knowledge silently forgets it everywhere. At the end it also exercises deleting a whole project and forgetting a user across projects.

**Ada** Run the memory search. Compare the shipping preferences and the three passages it found.

**James** These solve different problems. Use structured semantic memory to keep a current fact about this person. Use retrieval to find the relevant passage in documents. In a support agent, you may need both in the same turn.

**James** For a v3 agent that wakes in the background, decide how it learns its project and acting identity. If the job wakes at midnight, there’s no person at the keyboard to correct an accidental switch of project. Put that context in the application and storage boundary. Then test two projects with terms that overlap, the way this example does.

## 40:04 · Playground lab · should this purchase go through?

**James** The third example is about purchase policy. It builds demonstration transaction records and evaluates them. We’ll use the outcomes at three amounts. Fifty dollars, two hundred and fifty dollars, and fifteen hundred dollars. The example sets a review threshold of a hundred dollars and a hard limit of a thousand. Before you look at the terminal, what should happen to each purchase at an approved merchant?

**James** Watch the amounts. Fifty dollars is allowed. Two hundred and fifty needs approval. The blocked merchant is denied.

**James** There’s no money moving in this run. It’s exercising the decision logic developers would put before a payment. That makes it a good place to test values around the boundary. Try exactly a hundred dollars and one cent above it. Try the same basket at different merchants. Look at the recorded outcome and what the user is told to do next.

**Ada** Bring that back to v3. A workflow might hold a purchase for a person, but the underlying policy still needs to decide whether it’s eligible to proceed at all. And if the recipient or amount changes, the original approval should no longer authorize that altered call. The Playground teaches the business rule. The runtime gives the application a consistent place to enforce the tool decision and record what happened.

## 41:23 · Applications people can recognize

**Ada** Let’s finish with products. First, zSpreadsheet. The deliverable is familiar. Somebody asks for an Excel workbook and gets a file they can open and edit. One agent plans the sheets and formulas, another writes them through spreadsheet tools, and another handles formatting. A good way to judge the result is to open a formula cell and change an input. Does the workbook still do the calculation the user asked for?

**James** That’s team orchestration in a product people already understand. If I were extending it with v3, I’d consider a scheduled refresh for a weekly workbook. Let the job assemble a draft, check the expected sheets, and ask before sending it outside the team. That’s a design you can build on the framework. The case study on screen documents the existing workbook application.

**James** Amos is an accounting application people can reach by voice or chat. The interesting question for a developer is what happens behind a spoken sentence. “Show me this invoice” and “Post this entry” can sound equally simple, but one reads data and the other changes an accounting system. Design the tools and the authorization accordingly. The product page is a good example of why a voice interface needs a real application behind it.

**Ada** If I were adding v3 vision, I’d start with one document and one field. Can the reviewer see exactly where the amount was read? Can they keep the rest of the document local? If I were adding autonomy, I’d have the job prepare a reconciliation and leave a decision for a person. Those are specific extensions to evaluate with the team that owns the accounts.

**Ada** JobHunter gives us a third pattern. Finding opportunities, ranking them, tailoring material and submitting an application are different jobs. The case study shows a draft moving to an approval step before a consequential action. Its recruiter workflow also gives a person a chance to inspect outreach. The product page documents a locally captured demonstration with fixture records.

**James** Here the user’s judgment belongs near the end. A schedule could find interesting new roles while the user is away. A human still decides whether a particular application represents them accurately. In v3 you can connect those two moments through the same durable job, carry its context to the browser and record the decision. That’s where the framework’s autonomy and its permission model belong in the same conversation.

## 43:56 · Where to start

**Ada** If this is your first day with ADK-Rust, pick one of the three Playground labs. I’d start with graph recovery. It’s short, the arithmetic is visible, and you can predict the result. If you work on support tools, try project-scoped memory. If you own a system that changes records or spends money, try the purchase-policy example. Change one input and check whether the result matches your expectations.

**James** If you’re already building agents, take a job you run by hand and write down what starts it, how you know it’s done and which action needs a person. Open the autonomous starter and find all three in the code. Replace the notes and the publish tool with something your team understands. Start with a side effect you can inspect, like writing a single file.

**Ada** If you’re moving from v2, bring a small workflow you understand. Run it in Studio, interrupt it, then reconnect to the job. Check who owns the state, which tools need permission and which result tells you the job is done.

**Ada** For this checkout, our answer fits on one line. The original tests pass and the customer sees the correct total.

**Ada** Where would you start?

**James** One job, one tool, and one check you can trust. Run it in front of you. Then decide what you’re comfortable letting it do on its own.

## 45:15 · Vision in practice · Warehouse Watch and Claims Desk

**Ada** This is Warehouse Watch. Four cameras cover the same simulated warehouse. Watch camera one. A forklift is coming down the aisle, and someone is walking beside it.

**James** At twenty-two point eight seconds, the forklift passes within half a metre of the worker. The agent checks four seconds of footage around that moment. Is there a rack between them, or are they sharing an open aisle?

**Ada** Here’s the frame the supervisor gets. The report gives the distance, the speed, and where it happened. I can look at the clip and decide whether to sign off on the near miss.

**James** Now open Claims Desk. These are demonstration claims built around real crash photos. Look at the damage on this Chevrolet. The question is whether we’ve seen this particular photo before.

**Ada** On the left is the photo from claim four eighteen. Compare it with the one from claim four oh three. Someone cropped the picture and saved it again. The damage, the reflections, and the background still line up.

**James** The match scores point nine eight three. That’s enough for this desk to refer the claim to an adjuster. A match is a reason to look closer. The adjuster gets both photos and decides what happens next.

**Ada** Try Warehouse Watch or Claims Desk in the ADK-Rust Playground. Start a replay, open one case, and follow the evidence through to your decision. Both examples are linked below.
## 46:44 · One million downloads · Thank you

**Ada** ADK-Rust has passed one million downloads across its crates. If you’ve built an agent, shared an example, or helped another developer get started, thank you.

**James** Subscribe to Rust & Beyond for more hands-on ADK-Rust episodes. We’ll see you there.
