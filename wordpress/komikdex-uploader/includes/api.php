<?php
/**
 * The same requests and answers as the KomikDex website, so that the app treats
 * both alike. They go through admin-ajax.php: it works without permalinks, and
 * where the REST API is closed.
 */

defined( 'ABSPATH' ) || exit;

class KDX_Error extends Exception {
	public $status;

	public function __construct( $status, $message ) {
		parent::__construct( $message );
		$this->status = $status;
	}
}

add_action( 'wp_ajax_komikdex', 'kdx_answer' );
add_action( 'wp_ajax_nopriv_komikdex', 'kdx_answer' );

/** Https, except on the computer itself: the app takes nothing else. */
function kdx_scheme() {
	$host = wp_parse_url( site_url(), PHP_URL_HOST );
	return in_array( $host, array( 'localhost', '127.0.0.1' ), true ) ? 'http' : 'https';
}

function kdx_admin_url( $path ) {
	return set_url_scheme( admin_url( $path ), kdx_scheme() );
}

function kdx_api_url( $route, $query = array() ) {
	return kdx_admin_url( 'admin-ajax.php?' ) . http_build_query(
		array(
			'action' => 'komikdex',
			'route'  => $route,
		) + $query,
		'',
		'&'
	);
}

/** A text from the request, or "" for anything else. */
function kdx_text( $from, $name ) {
	return isset( $from[ $name ] ) && is_string( $from[ $name ] ) ? trim( $from[ $name ] ) : '';
}

function kdx_body() {
	$text = file_get_contents( 'php://input', false, null, 0, 1000001 );
	$body = strlen( $text ) > 1000000 ? null : json_decode( $text, true );
	if ( ! is_array( $body ) ) {
		throw new KDX_Error( 400, 'Permintaannya tidak bisa dibaca.' );
	}
	return $body;
}

function kdx_answer() {
	// Notices of other plugins would end up in the middle of the JSON.
	ini_set( 'display_errors', '0' ); // phpcs:ignore
	// A cookie of the browser counts for nothing here, only the token does.
	wp_set_current_user( 0 );
	try {
		$status = 200;
		$answer = array( 'data' => kdx_route( kdx_method(), kdx_text( wp_unslash( $_GET ), 'route' ) ) ); // phpcs:ignore
	} catch ( KDX_Error $error ) {
		$status = $error->status;
		$answer = array( 'message' => $error->getMessage() );
	} catch ( Throwable $error ) {
		error_log( 'KomikDex Uploader: ' . $error ); // phpcs:ignore
		$status = 500;
		$answer = array( 'message' => 'Ada yang salah di situs ini. Coba lagi, atau hubungi adminnya.' );
	}
	while ( ob_get_level() > 0 ) {
		ob_end_clean();
	}
	nocache_headers();
	wp_send_json( $answer, $status );
}

function kdx_method() {
	return isset( $_SERVER['REQUEST_METHOD'] ) ? $_SERVER['REQUEST_METHOD'] : 'GET'; // phpcs:ignore
}

function kdx_route( $method, $route ) {
	$query = wp_unslash( $_GET ); // phpcs:ignore
	switch ( "$method $route" ) {
		// Without a token.
		case 'GET info':
			return array(
				'plugin'    => KDX_VERSION,
				'name'      => kdx_plain( get_bloginfo( 'name' ) ),
				'supported' => kdx_supported(),
				'api'       => kdx_admin_url( 'admin-ajax.php' ),
			);
		case 'POST desktop/login/start':
			$name = sanitize_text_field( mb_substr( kdx_text( kdx_body(), 'deviceName' ), 0, 60 ) );
			return kdx_start_login( '' === $name ? 'PC' : $name );
		case 'POST desktop/login/poll':
			return kdx_poll_login( kdx_text( kdx_body(), 'deviceCode' ) );
		case 'POST page':
		case 'PUT page':
			return kdx_receive_page( $query );
	}

	$device = kdx_authenticate();
	if ( 'GET' === $method && preg_match( '#^chapters/by-manga/(\d+)$#D', $route, $match ) ) {
		return kdx_chapters( kdx_find_manga( $match[1] )->ID );
	}
	if ( 'GET' === $method && preg_match( '#^chapters/finalize-jobs/(\d+)$#D', $route, $match ) ) {
		// Making a chapter needs no waiting here: it is there, or it never was.
		if ( ! get_post_meta( (int) $match[1], KDX_FOLDER, true ) ) {
			throw new KDX_Error( 404, 'Chapternya tidak ditemukan.' );
		}
		return array( 'status' => 'DONE' );
	}
	if ( 'GET' === $method && preg_match( '#^desktop/library/chapters/(\d+)$#D', $route, $match ) ) {
		return kdx_library_chapter( (int) $match[1] );
	}
	if ( 'GET' === $method && preg_match( '#^manga/(\d+)$#D', $route, $match ) ) {
		return kdx_manga_details( kdx_find_manga( $match[1] ) );
	}
	switch ( "$method $route" ) {
		case 'GET desktop/library':
			return kdx_library();
		case 'GET desktop/me':
			return array(
				'user'   => kdx_describe_user( wp_get_current_user() ),
				'device' => array(
					'id'   => (int) $device->id,
					'name' => $device->name,
				),
			);
		case 'POST desktop/logout':
			global $wpdb;
			$wpdb->delete( kdx_table( 'tokens' ), array( 'id' => $device->id ) );
			return array( 'ok' => true );
		case 'GET uploads/rules':
			return kdx_rules();
		case 'GET groups/mine':
			return array( kdx_group() );
		case 'GET manga':
			// Shaped like a page of the KomikDex list.
			return array( 'data' => kdx_search_manga( kdx_text( $query, 'search' ), (int) kdx_text( $query, 'limit' ) ) );
		case 'POST chapters/presigned-urls':
			$body = kdx_body();
			kdx_find_manga( kdx_text( $body, 'mangaId' ) );
			return kdx_presign( isset( $body['files'] ) ? $body['files'] : null );
		case 'POST chapters/finalize':
			return array( 'jobId' => (string) kdx_create_chapter( kdx_body() ) );
	}
	throw new KDX_Error( 404, 'Plugin KomikDex Uploader di situs ini belum punya fitur itu. Perbarui pluginnya.' );
}
