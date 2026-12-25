<?php
/**
 * Signing in from the app. The app shows a code and opens a page in wp-admin;
 * after the person approves there, the app gets a token of its own. Only hashes
 * of codes and tokens are stored.
 */

defined( 'ABSPATH' ) || exit;

const KDX_LOGIN_SECONDS = 600;
/** Anyone can ask for a code, so the oldest ones make place. */
const KDX_MAX_LOGINS = 100;

function kdx_table( $name ) {
	global $wpdb;
	return $wpdb->prefix . 'kdx_' . $name;
}

function kdx_create_tables() {
	global $wpdb;
	require_once ABSPATH . 'wp-admin/includes/upgrade.php';
	$charset = $wpdb->get_charset_collate();
	dbDelta(
		'CREATE TABLE ' . kdx_table( 'tokens' ) . " (
			id bigint(20) unsigned NOT NULL AUTO_INCREMENT,
			user_id bigint(20) unsigned NOT NULL,
			name varchar(100) NOT NULL,
			hash char(64) NOT NULL,
			created int(10) unsigned NOT NULL,
			used int(10) unsigned NOT NULL,
			PRIMARY KEY  (id),
			UNIQUE KEY hash (hash),
			KEY user_id (user_id)
		) $charset;"
	);
	dbDelta(
		'CREATE TABLE ' . kdx_table( 'logins' ) . " (
			id bigint(20) unsigned NOT NULL AUTO_INCREMENT,
			hash char(64) NOT NULL,
			code varchar(16) NOT NULL,
			name varchar(100) NOT NULL,
			created int(10) unsigned NOT NULL,
			user_id bigint(20) unsigned NOT NULL DEFAULT 0,
			denied tinyint(1) NOT NULL DEFAULT 0,
			PRIMARY KEY  (id),
			UNIQUE KEY hash (hash),
			UNIQUE KEY code (code)
		) $charset;"
	);
}

function kdx_hash( $secret ) {
	return hash( 'sha256', $secret );
}

/** What it takes to upload; every request is checked again. */
function kdx_may_upload( $user ) {
	return user_can( $user, 'upload_files' ) && user_can( $user, 'publish_posts' );
}

function kdx_forget_expired_logins() {
	global $wpdb;
	$wpdb->query( $wpdb->prepare( 'DELETE FROM ' . kdx_table( 'logins' ) . ' WHERE created < %d', time() - KDX_LOGIN_SECONDS ) );
}

function kdx_start_login( $name ) {
	global $wpdb;
	kdx_forget_expired_logins();
	$table  = kdx_table( 'logins' );
	$device = bin2hex( random_bytes( 32 ) );
	// Without letters and digits that look alike.
	$alphabet = 'ABCDEFGHJKLMNPQRSTUVWXYZ23456789';
	$code     = '';
	for ( $i = 0; $i < 8; $i++ ) {
		$code .= $alphabet[ random_int( 0, 31 ) ];
	}
	$saved = $wpdb->insert(
		$table,
		array(
			'hash'    => kdx_hash( $device ),
			'code'    => $code,
			'name'    => $name,
			'created' => time(),
		)
	);
	if ( ! $saved ) {
		throw new KDX_Error( 500, 'Gagal memulai proses masuk. Coba lagi.' );
	}
	$oldest = $wpdb->get_var( $wpdb->prepare( "SELECT id FROM $table ORDER BY id DESC LIMIT 1 OFFSET %d", KDX_MAX_LOGINS ) );
	if ( $oldest ) {
		$wpdb->query( $wpdb->prepare( "DELETE FROM $table WHERE id <= %d", $oldest ) );
	}
	return array(
		'deviceCode' => $device,
		'userCode'   => kdx_show_code( $code ),
		'verifyUrl'  => kdx_admin_url( 'admin.php?page=komikdex&kode=' . $code ),
		'expiresIn'  => KDX_LOGIN_SECONDS,
		'interval'   => 3,
	);
}

function kdx_show_code( $code ) {
	return substr( $code, 0, 4 ) . '-' . substr( $code, 4 );
}

function kdx_find_login( $code ) {
	global $wpdb;
	return $wpdb->get_row(
		$wpdb->prepare(
			'SELECT * FROM ' . kdx_table( 'logins' ) . ' WHERE code = %s AND created >= %d AND user_id = 0 AND denied = 0',
			strtoupper( preg_replace( '/[^A-Za-z0-9]/', '', $code ) ),
			time() - KDX_LOGIN_SECONDS
		)
	);
}

function kdx_poll_login( $device ) {
	global $wpdb;
	$table = kdx_table( 'logins' );
	$login = $wpdb->get_row( $wpdb->prepare( "SELECT * FROM $table WHERE hash = %s AND created >= %d", kdx_hash( $device ), time() - KDX_LOGIN_SECONDS ) );
	if ( ! $login ) {
		return array( 'status' => 'expired' );
	}
	if ( ! $login->user_id && ! $login->denied ) {
		return array( 'status' => 'pending' );
	}
	// Whoever deletes the row gets the answer, so it is given only once.
	if ( ! $wpdb->delete( $table, array( 'id' => $login->id ) ) ) {
		return array( 'status' => 'expired' );
	}
	$user = $login->denied ? false : get_userdata( $login->user_id );
	if ( ! $user || ! kdx_may_upload( $user ) ) {
		return array( 'status' => 'denied' );
	}
	$token = 'kdxwp_' . bin2hex( random_bytes( 32 ) );
	$saved = $wpdb->insert(
		kdx_table( 'tokens' ),
		array(
			'user_id' => $user->ID,
			'name'    => $login->name,
			'hash'    => kdx_hash( $token ),
			'created' => time(),
			'used'    => time(),
		)
	);
	if ( ! $saved ) {
		throw new KDX_Error( 500, 'Gagal menyimpan perangkat. Coba lagi.' );
	}
	return array(
		'status' => 'approved',
		'token'  => $token,
		'user'   => kdx_describe_user( $user ),
	);
}

function kdx_describe_user( $user ) {
	return array(
		'id'          => (int) $user->ID,
		'username'    => $user->user_login,
		'displayName' => $user->display_name,
	);
}

/** Many hosts drop the Authorization header, so the app sends the token twice. */
function kdx_sent_token() {
	foreach ( array( 'HTTP_X_KOMIKDEX_TOKEN', 'HTTP_AUTHORIZATION', 'REDIRECT_HTTP_AUTHORIZATION' ) as $header ) {
		if ( ! empty( $_SERVER[ $header ] ) ) {
			return trim( preg_replace( '/^Bearer\s+/i', '', wp_unslash( $_SERVER[ $header ] ) ) );
		}
	}
	return '';
}

/** Makes the owner of the token the current user, or refuses the request. */
function kdx_authenticate() {
	global $wpdb;
	$token = kdx_sent_token();
	$row   = '' === $token ? null : $wpdb->get_row( $wpdb->prepare( 'SELECT * FROM ' . kdx_table( 'tokens' ) . ' WHERE hash = %s', kdx_hash( $token ) ) );
	$user  = $row ? get_userdata( $row->user_id ) : false;
	if ( ! $user ) {
		throw new KDX_Error( 401, 'Kamu sudah keluar. Masuk lagi.' );
	}
	wp_set_current_user( $user->ID );
	if ( ! kdx_may_upload( $user ) ) {
		throw new KDX_Error( 403, 'Akun ini tidak punya izin mengunggah di situs ini. Minta peran Penulis ke adminnya.' );
	}
	if ( $row->used < time() - HOUR_IN_SECONDS ) {
		$wpdb->update( kdx_table( 'tokens' ), array( 'used' => time() ), array( 'id' => $row->id ) );
	}
	return $row;
}

function kdx_revoke_all( $user_id ) {
	global $wpdb;
	$wpdb->delete( kdx_table( 'tokens' ), array( 'user_id' => $user_id ) );
}

add_action( 'deleted_user', 'kdx_revoke_all' );
add_action(
	'after_password_reset',
	function ( $user ) {
		kdx_revoke_all( $user->ID );
	}
);
add_action(
	'profile_update',
	function ( $user_id, $before ) {
		$user = get_userdata( $user_id );
		if ( $user && $user->user_pass !== $before->user_pass ) {
			kdx_revoke_all( $user_id );
		}
	},
	10,
	2
);
