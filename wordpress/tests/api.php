<?php
/** Talks to the plugin over HTTP as the app does, and looks at the result in WordPress. */

$_SERVER['HTTP_HOST'] = parse_url( getenv( 'SITE' ), PHP_URL_HOST );
require getenv( 'WP_DIR' ) . '/wp-load.php';
require_once ABSPATH . 'wp-admin/includes/plugin.php';

function check( $what, $ok, $seen = null ) {
	static $failed = 0;
	if ( null === $what ) {
		return $failed;
	}
	echo $ok ? "ok    $what\n" : "FAIL  $what: " . wp_json_encode( $seen ) . "\n";
	$failed += $ok ? 0 : 1;
}

function same( $what, $expected, $seen ) {
	check( $what, $expected === $seen, array( 'expected' => $expected, 'seen' => $seen ) );
}

/** Status and decoded answer. Several requests are sent at the same moment. */
function send_all( $requests ) {
	$multi = curl_multi_init();
	$open  = array();
	foreach ( $requests as $request ) {
		list( $method, $url, $body, $headers ) = $request + array( 2 => null, 3 => array() );
		$curl = curl_init( $url );
		curl_setopt_array(
			$curl,
			array(
				CURLOPT_CUSTOMREQUEST  => $method,
				CURLOPT_RETURNTRANSFER => true,
				CURLOPT_TIMEOUT        => 30,
				CURLOPT_PROXY          => '',
				CURLOPT_HTTPHEADER     => $headers,
			)
		);
		if ( null !== $body ) {
			curl_setopt( $curl, CURLOPT_POSTFIELDS, $body );
		}
		curl_multi_add_handle( $multi, $curl );
		$open[] = $curl;
	}
	do {
		curl_multi_exec( $multi, $busy );
		curl_multi_select( $multi, 0.1 );
	} while ( $busy );
	// The answers came from other processes, which this one's cache knows nothing of.
	wp_cache_flush();
	return array_map(
		function ( $curl ) {
			return array( curl_getinfo( $curl, CURLINFO_RESPONSE_CODE ), json_decode( curl_multi_getcontent( $curl ), true ) );
		},
		$open
	);
}

function request( $method, $route, $token = null, $body = null, $query = '', $header = 'X-KomikDex-Token: ' ) {
	$headers = array( 'Content-Type: application/json' );
	if ( $token ) {
		$headers[] = $header . $token;
	}
	return array( $method, getenv( 'SITE' ) . "/wp-admin/admin-ajax.php?action=komikdex&route=$route$query", null === $body ? null : wp_json_encode( $body ), $headers );
}

function api( ...$request ) {
	return send_all( array( request( ...$request ) ) )[0];
}

function picture( $width = 600, $height = 800, $type = 'webp' ) {
	$image = imagecreatetruecolor( $width, $height );
	imagefill( $image, 0, 0, imagecolorallocate( $image, wp_rand( 0, 255 ), 90, 90 ) );
	ob_start();
	'webp' === $type ? imagewebp( $image ) : imagepng( $image );
	return ob_get_clean();
}

function sign_in( $user_id ) {
	global $wpdb;
	list( , $start ) = api( 'POST', 'desktop/login/start', null, array( 'deviceName' => 'PC <b>uji</b>' ) );
	$start           = $start['data'];
	$device          = array( 'deviceCode' => $start['deviceCode'] );
	$pending         = api( 'POST', 'desktop/login/poll', null, $device )[1]['data'];
	$login           = kdx_find_login( $start['userCode'] );
	$wpdb->update( kdx_table( 'logins' ), array( 'user_id' => $user_id ), array( 'id' => $login->id ) );
	$done = api( 'POST', 'desktop/login/poll', null, $device )[1]['data'];
	return array( $pending, $done, api( 'POST', 'desktop/login/poll', null, $device )[1]['data'], $start );
}

function stage( $token, $manga, $count = 2 ) {
	$pages = array();
	for ( $i = 0; $i < $count; $i++ ) {
		$pages[] = picture();
	}
	$files = array_map(
		function ( $page ) {
			return array( 'contentType' => 'image/webp', 'size' => strlen( $page ) );
		},
		$pages
	);
	list( , $made ) = api( 'POST', 'chapters/presigned-urls', $token, array( 'mangaId' => $manga, 'files' => $files ) );
	foreach ( $made['data'] as $i => $target ) {
		same( 'a page is taken', 200, send_all( array( array( 'POST', $target['url'], $pages[ $i ], array( 'Content-Type: image/webp' ) ) ) )[0][0] );
	}
	return array_column( $made['data'], 'key' );
}

function numbers( $token, $manga ) {
	$list = array_column( api( 'GET', "chapters/by-manga/$manga", $token )[1]['data'], 'number' );
	sort( $list );
	return $list;
}

function files_in( $dir ) {
	return count( glob( $dir . '/*.webp' ) );
}

same( 'the plugin starts', null, activate_plugin( 'komikdex-uploader/komikdex-uploader.php' ) );
$users = array();
foreach ( array( 'author', 'editor', 'contributor' ) as $role ) {
	$users[ $role ] = wp_insert_user( array( 'user_login' => $role, 'user_pass' => 'password123', 'role' => $role, 'user_email' => "$role@example.test" ) );
}
wp_set_current_user( 1 );
$old   = '2026-01-01 00:00:00';
$manga = (string) wp_insert_post( array( 'post_type' => 'manga', 'post_status' => 'publish', 'post_title' => "Toko Buku & Senja's", 'post_name' => 'toko-buku', 'post_date' => $old ) );
$other = (string) wp_insert_post( array( 'post_type' => 'manga', 'post_status' => 'draft', 'post_title' => '夕焼け 100%' ) );
$term  = wp_insert_term( 'Toko Buku', 'category' )['term_id'];
wp_insert_post( array( 'post_type' => 'post', 'post_status' => 'publish', 'post_title' => 'Lama', 'post_category' => array( $term ), 'post_date' => $old, 'meta_input' => array( 'ero_seri' => $manga, 'ero_chapter' => '1 END' ) ) );

for ( $i = 0; $i < 50 && 0 === api( 'GET', 'info' )[0]; $i++ ) {
	usleep( 100000 );
}
same( 'info needs no token', true, api( 'GET', 'info' )[1]['data']['supported'] );

// Signing in.
list( $pending, $done, $again, $start ) = sign_in( $users['author'] );
same( 'a new sign-in waits', 'pending', $pending['status'] );
same( 'an approved one gives a token', 'approved', $done['status'] );
same( 'only once', 'expired', $again['status'] );
same( 'to the one who approved', 'author', $done['user']['username'] );
same( 'the code cannot be used again', null, kdx_find_login( $start['userCode'] ) );
$token = $done['token'];
same( 'the token is not stored', '0', $wpdb->get_var( $wpdb->prepare( 'SELECT COUNT(*) FROM ' . kdx_table( 'tokens' ) . ' WHERE hash = %s', $token ) ) );
same( 'the name of the computer has no markup', 'PC uji', api( 'GET', 'desktop/me', $token )[1]['data']['device']['name'] );
same( 'the usual header works too', 200, api( 'GET', 'desktop/me', $token, null, '', 'Authorization: Bearer ' )[0] );
same( 'a contributor may not connect', 'denied', sign_in( $users['contributor'] )[1]['status'] );
$editor = sign_in( $users['editor'] )[1]['token'];
for ( $i = 0; $i < 105; $i++ ) {
	kdx_start_login( 'banyak' );
}
same( 'unanswered sign-ins do not pile up', '100', $wpdb->get_var( 'SELECT COUNT(*) FROM ' . kdx_table( 'logins' ) ) );

// Without a token, or with only the cookie of a browser.
$cookie = 'Cookie: ' . LOGGED_IN_COOKIE . '=' . wp_generate_auth_cookie( 1, time() + 3600, 'logged_in' );
foreach ( array( 'GET desktop/me', 'GET manga', "GET chapters/by-manga/$manga", 'GET groups/mine', 'GET uploads/rules', 'POST chapters/presigned-urls', 'POST chapters/finalize', 'POST desktop/logout' ) as $route ) {
	list( $method, $path ) = explode( ' ', $route );
	same( "$route wants a token", 401, api( $method, $path )[0] );
	$sent      = request( $method, $path );
	$sent[3][] = $cookie;
	same( "$route takes no cookie", 401, send_all( array( $sent ) )[0][0] );
}

// Titles.
$titles = function ( $search ) use ( $token ) {
	return array_column( api( 'GET', 'manga', $token, null, '&limit=10&search=' . rawurlencode( $search ) )[1]['data']['data'], 'id' );
};
same( 'finds a title by some words', array( $manga ), $titles( 'senja toko' ) );
same( 'finds one in another script', array( $other ), $titles( '夕焼け' ) );
same( 'takes signs as signs', array(), $titles( "%' OR 1=1 -- x" ) );
same( 'gives titles as text', "Toko Buku & Senja's", api( 'GET', 'manga', $token, null, '&search=toko' )[1]['data']['data'][0]['title'] );
same( 'reads old numbers', array( 1 ), numbers( $token, $manga ) );
same( 'an unknown title', 404, api( 'GET', 'chapters/by-manga/99999', $token )[0] );

// A chapter at once.
$finalize = function ( $keys, $number, $more = array(), $who = null, $title = null ) use ( $token, $manga ) {
	return request( 'POST', 'chapters/finalize', $who ?: $token, $more + array( 'mangaId' => $title ?: $manga, 'number' => $number, 'stagingKeys' => $keys ) );
};
$send = function ( ...$arguments ) use ( $finalize ) {
	return send_all( array( $finalize( ...$arguments ) ) )[0];
};
list( $status, $made ) = $send( stage( $token, $manga ), 12.5, array( 'title' => "Hujan <i>'kedua'</i> \\ akhir" ) );
same( 'a chapter is made', 200, $status );
$post = get_post( (int) $made['data']['jobId'] );
same( 'it is public', 'publish', $post->post_status );
same( 'by the one who signed in', (string) $users['author'], $post->post_author );
same( 'its title', "Toko Buku & Senja's Chapter 12.5 - Hujan 'kedua' \\ akhir", kdx_plain( $post->post_title ) );
same( 'its number', '12.5', get_post_meta( $post->ID, 'ero_chapter', true ) );
same( 'its manga', $manga, get_post_meta( $post->ID, 'ero_seri', true ) );
same( 'its category is that of the others', array( $term ), wp_get_post_categories( $post->ID ) );
same( 'its pages', 2, substr_count( $post->post_content, '<img ' ) );
check( 'the manga counts as updated', get_post( (int) $manga )->post_modified_gmt > '2026-06-01' );
same( 'the job is done', 'DONE', api( 'GET', "chapters/finalize-jobs/$post->ID", $token )[1]['data']['status'] );
$dir = kdx_place( get_post_meta( $post->ID, '_kdx_folder', true ) )['file'];
same( 'the pages are there', 2, files_in( $dir ) );
same( 'and no longer staged', 0, files_in( kdx_place( 'staging' )['file'] ) );

// Not twice, also at the same moment.
same( 'the same number is refused', 409, $send( stage( $token, $manga ), 12.5 )[0] );
same( 'also one written differently', 409, $send( stage( $token, $manga ), 1 )[0] );
$both = array_column( send_all( array( $finalize( stage( $token, $manga ), 20 ), $finalize( stage( $token, $manga ), 20 ), $finalize( stage( $token, $manga ), 20 ) ) ), 0 );
sort( $both );
same( 'three at once make one', array( 200, 409, 409 ), $both );

// Draft and schedule.
$draft = $send( stage( $token, $manga ), 30, array( 'draft' => true ) )[1]['data']['jobId'];
same( 'a draft is one', 'draft', get_post_status( (int) $draft ) );
$at    = time() + 86400;
$later = (int) $send( stage( $token, $manga ), 31, array( 'publishAt' => gmdate( 'Y-m-d\TH:i:s\Z', $at ) ) )[1]['data']['jobId'];
same( 'a scheduled one waits', 'future', get_post_status( $later ) );
same( 'for the right moment', gmdate( 'Y-m-d H:i:s', $at ), get_post( $later )->post_date_gmt );
check( 'WordPress knows when', wp_next_scheduled( 'publish_future_post', array( $later ) ) === $at );
same( 'a schedule too far away', 400, $send( stage( $token, $manga ), 32, array( 'publishAt' => '2099-01-01T00:00:00Z' ) )[0] );
same( 'the app sees them all', array( 1, 12.5, 20, 30, 31 ), numbers( $token, $manga ) );

// Bad pages.
$ask   = function ( $files ) use ( $token, $manga ) {
	return api( 'POST', 'chapters/presigned-urls', $token, array( 'mangaId' => $manga, 'files' => $files ) );
};
$put   = function ( $url, $body ) {
	return send_all( array( array( 'POST', $url, $body, array( 'Content-Type: image/webp' ) ) ) )[0][0];
};
$code  = '<?php echo 1;' . str_repeat( ' ', 87 );
$url   = $ask( array( array( 'contentType' => 'image/webp', 'size' => 100 ) ) )[1]['data'][0]['url'];
same( 'code is no picture', 400, $put( $url, $code ) );
same( 'a changed address', 403, $put( str_replace( '.webp', '.php', $url ), $code ) );
same( 'another size', 403, $put( str_replace( 'size=100', 'size=101', $url ), $code . ' ' ) );
same( 'an expired address', 403, $put( preg_replace( '/until=\d+/', 'until=1', $url ), $code ) );
same( 'more than was announced', 500, $put( $url, $code . $code ) );
$png = picture( 300, 300, 'png' );
$url = $ask( array( array( 'contentType' => 'image/webp', 'size' => strlen( $png ) ) ) )[1]['data'][0]['url'];
same( 'another kind of picture', 400, $put( $url, $png ) );
same( 'a kind that is not taken', 400, $ask( array( array( 'contentType' => 'image/svg+xml', 'size' => 100 ) ) )[0] );
same( 'more than the host takes', 400, $ask( array( array( 'contentType' => 'image/webp', 'size' => 1048577 ) ) )[0] );
same( 'the app is told that limit', 1048576, api( 'GET', 'uploads/rules', $token )[1]['data']['maxBytes']['uncompressed'] );
$loose = array_filter( scandir( kdx_place( 'staging' )['file'] ), function ( $name ) { return preg_match( '/part|php/', $name ); } );
same( 'nothing of it stays', array(), array_values( $loose ) );

// Bad requests for a chapter.
$keys = stage( $token, $manga );
same( 'pages of someone else', 400, $send( $keys, 40, array(), $editor )[0] );
same( 'a path as page', 400, $send( array( '../../../wp-config.php' ), 40 )[0] );
same( 'a list as page', 400, $send( array( array( 'x' ) ), 40 )[0] );
same( 'the same page twice', 400, $send( array( $keys[0], $keys[0] ), 40 )[0] );
same( 'no pages', 400, $send( array(), 40 )[0] );
same( 'a text as number', 400, $send( $keys, '40' )[0] );
same( 'a chapter as manga', 404, $send( $keys, 40, array(), null, (string) $post->ID )[0] );
same( 'no body', 400, api( 'POST', 'chapters/finalize', $token )[0] );
same( 'after all that it still works', 200, $send( $keys, 40 )[0] );
$first = $send( stage( $token, $other, 1 ), 0, array(), null, $other );
same( 'the first chapter of a title', 200, $first[0] );

// Copies for the app.
$html = '<p><img class="a>b" src="data:image/gif;base64,xx" data-src="https://cdn.test/1.jpg?a=1&amp;b=2"><img src=\'//cdn.test/2.jpg\'/><IMG SRC=/wp-content/3.png><img alt="x"><img src="http://cdn.test/4.jpg" /></p>';
$own  = wp_insert_post( array( 'post_type' => 'post', 'post_status' => 'publish', 'post_title' => 'Punya tema', 'post_content' => $html, 'meta_input' => array( 'ero_seri' => $other, 'ero_chapter' => 'x' ) ) );
$hide = wp_insert_post( array( 'post_type' => 'post', 'post_status' => 'draft', 'post_title' => 'Rahasia', 'post_content' => $html, 'post_author' => 1, 'meta_input' => array( 'ero_seri' => $other, 'ero_chapter' => '9' ) ) );
$lock = wp_insert_post( array( 'post_type' => 'post', 'post_status' => 'publish', 'post_password' => 'x', 'post_title' => 'Terkunci', 'post_content' => $html, 'post_author' => 1, 'meta_input' => array( 'ero_seri' => $other, 'ero_chapter' => '8' ) ) );
$library = api( 'GET', 'desktop/library', $token )[1]['data'];
$listed  = array_column( $library['chapters'], null, 'id' );
same( 'the library has both titles', 2, count( $library['mangas'] ) );
same( 'and counts pages', 4, $listed[ $own ]['pages'] );
same( 'and has the title of a chapter alone', "Hujan 'kedua' \\ akhir", $listed[ $post->ID ]['title'] );
same( 'but no draft of someone else', false, isset( $listed[ $hide ] ) );
same( 'nor one behind a password', false, isset( $listed[ $lock ] ) );
same( 'an editor sees those', true, isset( array_column( api( 'GET', 'desktop/library', $editor )[1]['data']['chapters'], null, 'id' )[ $hide ] ) );
$one = api( 'GET', "desktop/library/chapters/$own", $token )[1]['data'];
same( 'both agree on the version', $listed[ $own ]['version'], $one['version'] );
same(
	'addresses the app can load',
	array( 'https://cdn.test/1.jpg?a=1&b=2', 'http://cdn.test/2.jpg', getenv( 'SITE' ) . '/wp-content/3.png', 'https://cdn.test/4.jpg' ),
	array_map(
		function ( $url ) {
			// The test site itself is on http.
			return str_replace( 'https://cdn.test/2.jpg', 'http://cdn.test/2.jpg', $url );
		},
		array_column( $one['pages'], 'url' )
	)
);
same( 'a draft of someone else has no pages', 404, api( 'GET', "desktop/library/chapters/$hide", $token )[0] );
same( 'nor has a post that is no chapter', 404, api( 'GET', 'desktop/library/chapters/1', $token )[0] );
same( 'a title has details', "Toko Buku & Senja's", api( 'GET', "manga/$manga", $token )[1]['data']['title'] );
wp_update_post( array( 'ID' => (int) $other, 'post_content' => 'Belum diumumkan', 'post_author' => 1 ) );
same( 'an unpublished title of someone else has none', array( 'id', 'title' ), array_keys( api( 'GET', "manga/$other", $token )[1]['data'] ) );
same( 'only with a token', 401, api( 'GET', 'desktop/library' )[0] );

// Cleaning up.
wp_trash_post( $post->ID );
same( 'the trash keeps the pages', 2, files_in( $dir ) );
check( 'but frees the number', ! in_array( 12.5, numbers( $token, $manga ), true ) );
wp_delete_post( $post->ID, true );
same( 'deleting for good does not', false, is_dir( $dir ) );
$left = kdx_place( 'staging/' . stage( $token, $manga, 1 )[0] )['file'];
touch( $left, time() - KDX_STAGING_SECONDS - 10 );
kdx_sweep_staging();
clearstatcache();
same( 'forgotten pages are swept', false, file_exists( $left ) );

// Losing access.
$user = new WP_User( $users['author'] );
$user->set_role( 'subscriber' );
same( 'a lost role counts at once', 403, api( 'GET', 'desktop/me', $token )[0] );
$user->set_role( 'author' );
wp_update_user( array( 'ID' => $users['author'], 'user_pass' => 'another-password' ) );
same( 'a new password signs the app out', 401, api( 'GET', 'desktop/me', $token )[0] );
same( 'signing out', 200, api( 'POST', 'desktop/logout', $editor )[0] );
same( 'is for good', 401, api( 'GET', 'desktop/me', $editor )[0] );

$failed = check( null, true );
echo $failed ? "\n$failed failed\n" : "\nall passed\n";
exit( $failed ? 1 : 0 );
