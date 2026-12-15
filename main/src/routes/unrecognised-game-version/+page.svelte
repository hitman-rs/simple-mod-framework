<script lang="ts">
	import * as m from "$lib/paraglide/messages"
</script>

<div class="max-h-[90vh] overflow-y-auto">
	<div>
		<h1 class="text-6xl 2xl:text-7xl font-bold">
			{m.UnrecognisedGameVersion()}
			<sl-button
				pill
				variant="primary"
				size="large"
				onclick={() => {
					const utterance = new SpeechSynthesisUtterance(`${m.UnrecognisedGameVersion()}. ${m.UnrecognisedGameVersionDesc()} ${m.UnrecognisedGameVersionDesc2()}`)
					utterance.rate = 0.8
					speechSynthesis.speak(utterance)
				}}
			>
				<sl-icon name="volume-up"></sl-icon>
				{m.ReadAloudButton()}
			</sl-button>
		</h1>
		<p class="mt-4 text-3xl 2xl:text-5xl font-bold">{m.UnrecognisedGameVersionReadReminder()}</p>
	</div>
	<p class="pt-8 text-3xl 2xl:text-4xl font-bold text-purple-300">{m.UnrecognisedGameVersionNotUpdatedDesc()}</p>
	<p class="pt-8 2xl:pt-8 text-3xl 2xl:text-4xl font-bold text-yellow-300">{m.UnrecognisedGameVersionDesc()}</p>
	<p class="pt-8 text-3xl 2xl:text-4xl font-bold text-green-300">{m.UnrecognisedGameVersionUpdatedDesc()}</p>
	<p class="pt-8 2xl:pt-8 text-3xl 2xl:text-4xl font-bold text-cyan-300">{m.UnrecognisedGameVersionDesc2()}</p>
</div>
