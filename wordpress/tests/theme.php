<?php
// The part of a Themesia theme that the plugin relies on.
add_action(
	'init',
	function () {
		register_post_type( 'manga', array( 'public' => true, 'label' => 'Manga' ) );
	}
);
